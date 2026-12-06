use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};
use zeroize::Zeroize;

use crate::ci_secret_crypto;

use super::super::{private_response, read_json};
use super::{
    RepositoryState, api_error, authorize_admin, authorize_read, lock_write_policy,
    pipelines::control_error, require_admin, store_unavailable,
};

const SECRET_BODY_LIMIT: usize = 1 << 20;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/secrets", get(list).put(put))
        .route(
            "/api/repos/{owner}/{name}/secrets/{secret_name}",
            delete(remove),
        )
}

#[derive(Serialize)]
struct Secret {
    id: i64,
    name: String,
    updated_at: String,
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, actor) = authorize_read(&state, &headers, &owner, &name).await?;
    require_admin(&state, repository.id, actor.id).await?;
    let secrets = state
        .store
        .list_ci_secrets(repository.id, actor.id)
        .await
        .map_err(store_unavailable)?
        .into_iter()
        .map(|secret| Secret {
            id: secret.id,
            name: secret.name,
            updated_at: DateTime::parse_from_rfc3339(&secret.updated_at)
                .map(|time| time.to_utc().to_rfc3339_opts(SecondsFormat::Secs, true))
                .unwrap_or_else(|_| "0001-01-01T00:00:00Z".into()),
        })
        .collect::<Vec<_>>();
    Ok(private_response(Json(secrets).into_response()))
}

#[derive(Deserialize)]
struct PutSecret {
    #[serde(default)]
    name: String,
    #[serde(default)]
    value: String,
}

impl Drop for PutSecret {
    fn drop(&mut self) {
        self.value.zeroize();
    }
}

async fn put(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repository, previous_actor) = authorize_admin(&state, &headers, &owner, &name).await?;
    let mut secret: PutSecret = read_json(request, SECRET_BODY_LIMIT).await?;
    if !valid_name(&secret.name) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "name must be UPPER_SNAKE_CASE",
        ));
    }
    let key = ci_secret_crypto::load_key(&state.data_dir)
        .await
        .map_err(|error| {
            eprintln!("CI key unavailable: {error:#}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "secret key not configured")
        })?;
    let encrypted = ci_secret_crypto::encrypt(&key, &secret.value).map_err(|error| {
        eprintln!("CI secret encryption failed: {error:#}");
        api_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not encrypt CI secret",
        )
    })?;
    let secret_name = std::mem::take(&mut secret.name);
    drop(secret);
    let _policy = lock_write_policy(&state, repository.id).await?;
    let (current, actor) = authorize_admin(&state, &headers, &owner, &name).await?;
    require_same_repository(current.id, repository.id)?;
    if actor.id != previous_actor.id {
        return Err(api_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    let id = state
        .store
        .put_ci_secret(&current, &actor, &secret_name, &encrypted)
        .await
        .map_err(|error| control_error(error, "could not save CI secret"))?;
    Ok(private_response(
        Json(serde_json::json!({ "id": id })).into_response(),
    ))
}

async fn remove(
    State(state): State<RepositoryState>,
    Path((owner, name, secret_name)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, previous_actor) = authorize_admin(&state, &headers, &owner, &name).await?;
    let missing = || api_error(StatusCode::NOT_FOUND, "not found");
    if !valid_name(&secret_name) {
        return Err(missing());
    }
    let _policy = lock_write_policy(&state, repository.id).await?;
    let (current, actor) = authorize_admin(&state, &headers, &owner, &name).await?;
    require_same_repository(current.id, repository.id)?;
    if actor.id != previous_actor.id {
        return Err(api_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    if !state
        .store
        .delete_ci_secret(&current, &actor, &secret_name)
        .await
        .map_err(|error| control_error(error, "could not delete CI secret"))?
    {
        return Err(missing());
    }
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && name
            .bytes()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || byte == b'_')
}

fn require_same_repository(current: i64, expected: i64) -> Result<(), Response> {
    if current != expected {
        return Err(api_error(StatusCode::CONFLICT, "repository moved"));
    }
    Ok(())
}
