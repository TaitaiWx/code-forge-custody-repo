use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use forged_store::{AlertChange, AlertInput};
use serde_json::json;
use tokio::sync::Semaphore;

use super::{
    AccountState, admin_directory::read_error, request::login_context, site_admin, unauthorized,
};
use crate::http::{api_error, private_response, read_json, write_auth};

const BODY_LIMIT: usize = 16 * 1024;
static TEST_DELIVERIES: Semaphore = Semaphore::const_new(4);

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/alerts", get(list).post(upsert))
        .route("/api/admin/alerts/{id}", delete(remove))
        .route("/api/admin/alerts/{id}/test", post(test))
}

async fn list(State(state): State<AccountState>, headers: HeaderMap) -> Result<Response, Response> {
    let (admin, method) = site_admin(&state, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let rules = state
        .store
        .admin_alert_rules(admin.id, credential)
        .await
        .map_err(read_error)?;
    Ok(private_response(Json(rules).into_response()))
}

async fn upsert(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (admin, method) = site_admin(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &admin, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let audit = login_context(&state, &request);
    let input = validate(read_json(request, BODY_LIMIT).await?)?;
    let id = state
        .store
        .change_alert_rule(
            admin.id,
            credential,
            AlertChange::Upsert(input),
            audit.as_context(),
        )
        .await
        .map_err(read_error)?
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "alert could not be saved"))?;
    Ok(private_response(Json(json!({"id": id})).into_response()))
}

async fn remove(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let id = parse_id(&id)?;
    let headers = request.headers();
    let (admin, method) = site_admin(&state, headers).await?;
    write_auth::require_mutation(&state.store, &admin, method, headers).await?;
    let credential = method.account(headers).ok_or_else(unauthorized)?;
    let audit = login_context(&state, &request);
    state
        .store
        .change_alert_rule(
            admin.id,
            credential,
            AlertChange::Delete(id),
            audit.as_context(),
        )
        .await
        .map_err(read_error)?
        .ok_or_else(not_found)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn test(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let id = parse_id(&id)?;
    let (admin, method) = site_admin(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &admin, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let alert = state
        .store
        .admin_alert_rule(admin.id, credential, id)
        .await
        .map_err(read_error)?
        .ok_or_else(not_found)?;
    let _slot = TEST_DELIVERIES.try_acquire().map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "alert test capacity is in use",
        )
    })?;
    crate::alerts::send_test(state.config.webhook_public_only, alert)
        .await
        .map_err(|error| {
            eprintln!("alert {id} test delivery failed: {error:#}");
            api_error(StatusCode::BAD_GATEWAY, "webhook delivery failed")
        })?;
    Ok(private_response(
        Json(json!({"status": "delivered"})).into_response(),
    ))
}

fn validate(mut input: AlertInput) -> Result<AlertInput, Response> {
    input.name = input.name.trim().to_owned();
    input.webhook_url = input.webhook_url.trim().to_owned();
    if input.name.is_empty() || input.name.contains('\0') {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "valid alert name required",
        ));
    }
    if !matches!(
        input.metric.as_str(),
        "ci_queue_depth" | "ci_active_jobs" | "disk_pct" | "webhook_pending" | "failed_pushes_5m"
    ) {
        return Err(api_error(StatusCode::BAD_REQUEST, "unknown alert metric"));
    }
    if !matches!(input.op.as_str(), ">" | "<") || !input.threshold.is_finite() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid comparison or threshold",
        ));
    }
    if input.transformer.is_empty() {
        input.transformer = "raw".into();
    }
    if !matches!(input.transformer.as_str(), "raw" | "slack") {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid alert transformer",
        ));
    }
    crate::alerts::webhook_url(&input.webhook_url)
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid alert webhook URL"))?;
    Ok(input)
}

fn parse_id(value: &str) -> Result<i64, Response> {
    value
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "bad id"))
}

fn not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "alert not found")
}
