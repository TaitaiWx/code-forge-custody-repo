use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use forged_store::{AuditSinkChange, AuditSinkError};
use serde_json::json;

use super::{
    AccountState, admin_only, request::login_context, site_admin, unauthorized, unavailable,
};
use crate::http::{api_error, private_response, read_json, write_auth};

const BODY_LIMIT: usize = 16 * 1024;

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/audit-sinks", get(list).post(create))
        .route("/api/admin/audit-sinks/{id}", put(update).delete(delete))
}

async fn list(State(state): State<AccountState>, headers: HeaderMap) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let sinks = state.store.audit_sinks().await.map_err(unavailable)?;
    Ok(private_response(Json(sinks).into_response()))
}

async fn create(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let id = change(&state, request, Mutation::Create).await?;
    Ok(private_response(
        (StatusCode::CREATED, Json(json!({"id": id}))).into_response(),
    ))
}

async fn update(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    change(&state, request, Mutation::Update(parse_id(&id)?)).await?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn delete(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    change(&state, request, Mutation::Delete(parse_id(&id)?)).await?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

enum Mutation {
    Create,
    Update(i64),
    Delete(i64),
}

async fn change(
    state: &AccountState,
    request: Request,
    mutation: Mutation,
) -> Result<i64, Response> {
    let headers = request.headers().clone();
    let (actor, method) = site_admin(state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let context = login_context(state, &request);
    let change = match mutation {
        Mutation::Create => AuditSinkChange::Create(read_json(request, BODY_LIMIT).await?),
        Mutation::Update(id) => AuditSinkChange::Update(id, read_json(request, BODY_LIMIT).await?),
        Mutation::Delete(id) => AuditSinkChange::Delete(id),
    };
    state
        .store
        .change_audit_sink(actor.id, credential, change, context.as_context())
        .await
        .map_err(|error| match error {
            AuditSinkError::Forbidden => admin_only(),
            AuditSinkError::Missing => api_error(StatusCode::NOT_FOUND, "audit sink not found"),
            AuditSinkError::Invalid => api_error(
                StatusCode::BAD_REQUEST,
                "invalid audit sink kind, target, or settings",
            ),
            AuditSinkError::Unavailable(error) => unavailable(error),
        })
}

fn parse_id(id: &str) -> Result<i64, Response> {
    id.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid audit sink ID"))
}
