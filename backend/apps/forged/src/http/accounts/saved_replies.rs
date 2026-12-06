use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use forged_store::{AccountMutationRejected, Identity, SavedReplyError};
use serde::Deserialize;

use super::{AccountState, api_error, private_response, unauthorized, unavailable, write_auth};
use crate::http::read_json;

const BODY_LIMIT: usize = 1024 * 1024;

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/account/saved-replies", get(list).post(create))
        .route("/api/account/saved-replies/{id}", delete(remove))
}

async fn list(State(state): State<AccountState>, headers: HeaderMap) -> Result<Response, Response> {
    let (actor, method) = authenticate(&state, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let replies = state
        .store
        .saved_replies(actor.id, credential)
        .await
        .map_err(reply_error)?;
    Ok(private_response(Json(replies).into_response()))
}

#[derive(Deserialize)]
struct NewReply {
    title: Option<String>,
    body: Option<String>,
}

async fn create(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, method) = authenticate(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let input: NewReply = read_json(request, BODY_LIMIT).await?;
    let id = state
        .store
        .create_saved_reply(
            &actor,
            credential,
            input.title.as_deref().unwrap_or_default(),
            input.body.as_deref().unwrap_or_default(),
        )
        .await
        .map_err(reply_error)?;
    Ok(private_response(
        (StatusCode::CREATED, Json(serde_json::json!({"id": id}))).into_response(),
    ))
}

async fn remove(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, method) = authenticate(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let id = id
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    state
        .store
        .delete_saved_reply(&actor, credential, id)
        .await
        .map_err(reply_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn authenticate(
    state: &AccountState,
    headers: &HeaderMap,
) -> Result<(Identity, write_auth::Credential), Response> {
    write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(unauthorized)
}

fn reply_error(error: SavedReplyError) -> Response {
    match error {
        SavedReplyError::Missing => api_error(StatusCode::NOT_FOUND, "saved reply not found"),
        SavedReplyError::Duplicate => api_error(
            StatusCode::BAD_REQUEST,
            "saved reply title is already in use",
        ),
        SavedReplyError::Invalid => {
            api_error(StatusCode::BAD_REQUEST, "valid title and body required")
        }
        SavedReplyError::Account(AccountMutationRejected::Inactive) => unauthorized(),
        SavedReplyError::Account(AccountMutationRejected::Maintenance) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        SavedReplyError::Account(error) => unavailable(error.into()),
        SavedReplyError::Database(error) => unavailable(error),
    }
}
