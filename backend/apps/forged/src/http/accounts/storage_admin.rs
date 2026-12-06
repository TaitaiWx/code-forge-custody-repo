use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use forged_store::{StorageAdminChange, StorageAdminError};
use serde::Deserialize;

use super::{
    AccountState, admin_only, authorize, request::login_context, site_admin, unauthorized,
    unavailable,
};
use crate::http::{api_error, private_response, read_json, write_auth};

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/storage", get(overview))
        .route("/api/admin/trash", get(trash))
        .route(
            "/api/admin/trash/package/{id}/restore",
            post(restore_package),
        )
        .route("/api/admin/repos/{id}/health/clear", post(clear_health))
        .route("/api/admin/users/{id}/quota", put(set_quota))
        .route("/api/account/quota", get(quota))
}

async fn overview(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, method) = site_admin(&state, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let overview = state
        .store
        .storage_overview(actor.id, credential)
        .await
        .map_err(storage_error)?;
    Ok(private_response(Json(overview).into_response()))
}

async fn trash(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, method) = site_admin(&state, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let trash = state
        .store
        .storage_trash(actor.id, credential, state.config.trash_retain_days)
        .await
        .map_err(storage_error)?;
    Ok(private_response(Json(trash).into_response()))
}

async fn quota(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = authorize(&state, &headers).await?;
    let usage = state
        .store
        .user_quota_usage(actor.id)
        .await
        .map_err(unavailable)?
        .ok_or_else(unauthorized)?;
    Ok(private_response(Json(usage).into_response()))
}

async fn clear_health(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    change(
        &state,
        request,
        |_, id| async move { Ok(StorageAdminChange::ClearRepositoryHealth(id)) },
        id,
    )
    .await
}

async fn restore_package(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    change(
        &state,
        request,
        |_, id| async move { Ok(StorageAdminChange::RestorePackage(id)) },
        id,
    )
    .await
}

#[derive(Deserialize)]
struct QuotaRequest {
    quota_bytes: i64,
}

async fn set_quota(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    change(
        &state,
        request,
        |request, id| async move {
            let input: QuotaRequest = read_json(request, 16 * 1024).await?;
            Ok(StorageAdminChange::SetUserQuota {
                id,
                bytes: input.quota_bytes,
            })
        },
        id,
    )
    .await
}

async fn change<F>(
    state: &AccountState,
    request: Request,
    operation: impl FnOnce(Request, i64) -> F,
    id: String,
) -> Result<Response, Response>
where
    F: Future<Output = Result<StorageAdminChange, Response>>,
{
    let headers = request.headers().clone();
    let (actor, method) = site_admin(state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let id = id
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "bad id"))?;
    let context = login_context(state, &request);
    let change = operation(request, id).await?;
    state
        .store
        .change_storage_admin(actor.id, credential, context.as_context(), change)
        .await
        .map_err(storage_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

fn storage_error(error: StorageAdminError) -> Response {
    match error {
        StorageAdminError::Forbidden => admin_only(),
        StorageAdminError::NotFound => api_error(StatusCode::BAD_REQUEST, "not found"),
        StorageAdminError::InvalidQuota => {
            api_error(StatusCode::BAD_REQUEST, "quota must be nonnegative")
        }
        StorageAdminError::Conflict => {
            api_error(StatusCode::CONFLICT, "trash changed; reload and retry")
        }
        StorageAdminError::Database(error) => unavailable(error),
    }
}
