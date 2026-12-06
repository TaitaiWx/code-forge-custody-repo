use axum::{
    Json, Router,
    extract::{Path, RawQuery, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{AccountCredential, AccountMutationRejected, Identity, NotificationPreferences};
use serde_json::json;

use super::{api_error, private_response, read_json, repository::RepositoryState, write_auth};

const BODY_LIMIT: usize = 25 << 20;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut preferences = get(get_preferences);
    let mut router = Router::new()
        .route("/api/notifications", get(list))
        .route("/api/notifications/unread-count", get(unread_count));
    if writes {
        preferences = preferences.put(set_preferences);
        router = router
            .route("/api/notifications/{id}/read", post(mark_read))
            .route("/api/notifications/read-all", post(mark_all_read));
    }
    router.route("/api/account/notif-prefs", preferences)
}

async fn list(
    State(state): State<RepositoryState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let query = query.as_deref().unwrap_or_default().as_bytes();
    let limit = url::form_urlencoded::parse(query)
        .find(|(key, _)| key == "limit")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or_default();
    let unread_only = url::form_urlencoded::parse(query)
        .find(|(key, _)| key == "unread")
        .is_some_and(|(_, value)| value == "1");
    let notifications = state
        .store
        .list_notifications(actor.id, unread_only, limit)
        .await
        .map_err(store_error)?;
    Ok(private_response(Json(notifications).into_response()))
}

async fn unread_count(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let unread = state
        .store
        .unread_notification_count(actor.id)
        .await
        .map_err(store_error)?;
    Ok(private_response(
        Json(json!({ "unread": unread })).into_response(),
    ))
}

async fn mark_read(
    State(state): State<RepositoryState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = authorize_mutation(&state, &headers).await?;
    let id = id
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    let marked = state
        .store
        .mark_notification_read(&actor, credential, id)
        .await
        .map_err(store_error)?;
    if !marked {
        return Err(api_error(StatusCode::NOT_FOUND, "not found"));
    }
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn mark_all_read(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = authorize_mutation(&state, &headers).await?;
    state
        .store
        .mark_all_notifications_read(&actor, credential)
        .await
        .map_err(store_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn get_preferences(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let preferences = state
        .store
        .notification_preferences(actor.id)
        .await
        .map_err(store_error)?;
    Ok(private_response(Json(preferences).into_response()))
}

async fn set_preferences(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = authorize_mutation(&state, &headers).await?;
    let input = read_json::<Option<NotificationPreferences>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    state
        .store
        .set_notification_preferences(&actor, credential, &input)
        .await
        .map_err(store_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn identify(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<(Identity, write_auth::Credential), Response> {
    write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(unauthorized)
}

async fn authorize_mutation<'a>(
    state: &RepositoryState,
    headers: &'a HeaderMap,
) -> Result<(Identity, AccountCredential<'a>), Response> {
    let (actor, credential) = identify(state, headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
    let credential = credential.account(headers).ok_or_else(unauthorized)?;
    Ok((actor, credential))
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "unauthorized")
}

fn store_error(error: anyhow::Error) -> Response {
    match error.downcast_ref::<AccountMutationRejected>() {
        Some(AccountMutationRejected::Inactive) => unauthorized(),
        Some(AccountMutationRejected::Maintenance) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        _ => {
            eprintln!("notifications unavailable: {error:#}");
            api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "notifications unavailable",
            )
        }
    }
}
