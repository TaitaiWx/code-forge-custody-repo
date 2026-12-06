use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, Uri},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::{AdminPage, StorageAdminError};

use crate::http::api::RepositoryDto;

use super::{AccountState, admin_only, private_response, site_admin, unauthorized, unavailable};

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/users", get(users))
        .route("/api/admin/repos", get(repositories))
        .route("/api/admin/activity", get(activity))
}

async fn users(
    State(state): State<AccountState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Response> {
    let (admin, method) = site_admin(&state, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let (limit, offset) = pagination(&uri);
    let page = state
        .store
        .admin_list_users(admin.id, credential, limit, offset)
        .await
        .map_err(read_error)?;
    Ok(private_response(Json(page).into_response()))
}

async fn repositories(
    State(state): State<AccountState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Response> {
    let (admin, method) = site_admin(&state, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let (limit, offset) = pagination(&uri);
    let page = state
        .store
        .admin_list_repositories(admin.id, credential, limit, offset)
        .await
        .map_err(read_error)?;
    Ok(private_response(
        Json(AdminPage {
            items: page.items.into_iter().map(RepositoryDto::summary).collect(),
            total: page.total,
            limit: page.limit,
            offset: page.offset,
        })
        .into_response(),
    ))
}

async fn activity(
    State(state): State<AccountState>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Response> {
    let (admin, method) = site_admin(&state, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let (limit, offset) = pagination(&uri);
    let page = state
        .store
        .admin_list_activity(admin.id, credential, limit, offset)
        .await
        .map_err(read_error)?;
    Ok(private_response(Json(page).into_response()))
}

fn pagination(uri: &Uri) -> (i64, i64) {
    let params = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes());
    let value = |name| {
        params
            .clone()
            .find(|(key, _)| key == name)
            .and_then(|(_, value)| value.parse::<i64>().ok())
            .unwrap_or_default()
    };
    (value("limit"), value("offset"))
}

pub(super) fn read_error(error: StorageAdminError) -> Response {
    match error {
        StorageAdminError::Forbidden => admin_only(),
        StorageAdminError::Database(error) => unavailable(error),
        error => unavailable(anyhow::anyhow!("site administration read: {error:?}")),
    }
}
