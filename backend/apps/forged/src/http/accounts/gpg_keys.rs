use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use forged_git::{GpgPublicKey, MAX_GPG_KEY_BYTES};
use forged_store::{AccountMutationRejected, Identity, NewGpgKey};
use serde::Deserialize;
use tokio::sync::Semaphore;

use super::{AccountState, api_error, private_response, unauthorized, unavailable, write_auth};
use crate::http::read_json;

static KEY_SLOTS: Semaphore = Semaphore::const_new(4);

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/account/gpg-keys", get(list).post(add))
        .route("/api/account/gpg-keys/{id}", delete(remove))
}

async fn list(State(state): State<AccountState>, headers: HeaderMap) -> Result<Response, Response> {
    let (actor, method) = authenticate(&state, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let keys = state
        .store
        .account_gpg_keys(actor.id, credential)
        .await
        .map_err(key_error)?;
    Ok(private_response(Json(keys).into_response()))
}

#[derive(Deserialize)]
struct PublicKeyInput {
    public_key: String,
}

async fn add(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, method) = authenticate(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let input: PublicKeyInput = read_json(request, MAX_GPG_KEY_BYTES * 2).await?;
    let slot = KEY_SLOTS.try_acquire().map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "public key capacity is in use",
        )
    })?;
    let key = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        GpgPublicKey::parse(&input.public_key)
    })
    .await
    .map_err(|error| unavailable(error.into()))?
    .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid OpenPGP public key"))?;
    let id = state
        .store
        .add_gpg_key(
            &actor,
            credential,
            NewGpgKey {
                key_id: &key.key_id,
                fingerprint: &key.fingerprint,
                armored: &key.armored,
                emails: &key.emails,
                handles: &key.handles,
            },
        )
        .await
        .map_err(key_error)?
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "public key is already registered"))?;
    Ok(private_response(
        (StatusCode::CREATED, Json(serde_json::json!({
            "id": id, "key_id": key.key_id, "fingerprint": key.fingerprint, "emails": key.emails,
        }))).into_response(),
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
        .parse::<i64>()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    if !state
        .store
        .remove_gpg_key(&actor, credential, id)
        .await
        .map_err(key_error)?
    {
        return Err(api_error(StatusCode::NOT_FOUND, "public key not found"));
    }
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

fn key_error(error: anyhow::Error) -> Response {
    match error.downcast_ref::<AccountMutationRejected>() {
        Some(AccountMutationRejected::Inactive) => unauthorized(),
        Some(AccountMutationRejected::Maintenance) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        _ => unavailable(error),
    }
}
