use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use chrono::{DateTime, SecondsFormat};
use serde::{Deserialize, Serialize};

use crate::ssh::registered_fingerprint;

use super::{api_error, private_response, read_json, repository::RepositoryState, write_auth};

const MAX_REQUEST_BYTES: usize = 64 * 1024;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/user/keys", get(list).post(create))
        .route("/api/user/keys/{id}", delete(remove))
}

#[derive(Serialize)]
struct Key {
    id: i64,
    title: String,
    fingerprint: String,
    public_key: String,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    last_used_at: Option<String>,
}

async fn list(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let keys = state
        .store
        .account_ssh_keys(actor.id)
        .await
        .map_err(unavailable)?
        .into_iter()
        .map(|row| Key {
            id: row.id,
            title: row.title,
            fingerprint: row.fingerprint,
            public_key: row.public_key,
            created_at: timestamp(&row.created_at),
            last_used_at: row.last_used_at.as_deref().map(timestamp),
        })
        .collect::<Vec<_>>();
    Ok(private_response(Json(keys).into_response()))
}

#[derive(Deserialize)]
struct NewKey {
    #[serde(default)]
    title: String,
    #[serde(default)]
    public_key: String,
}

async fn create(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = identify_writer(&state, &headers).await?;
    let input: NewKey = read_json(request, MAX_REQUEST_BYTES).await?;
    let public_key = input.public_key.trim();
    if input.title.is_empty() || public_key.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "title and public_key required",
        ));
    }
    if input.title.contains('\0') || public_key.contains(['\n', '\r', '\0']) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid SSH public key or title",
        ));
    }
    let fingerprint = registered_fingerprint(public_key).map_err(|_| {
        api_error(
            StatusCode::BAD_REQUEST,
            "invalid SSH public key or unsupported user certificate",
        )
    })?;
    let id = state
        .store
        .add_account_ssh_key(actor.id, credential, &input.title, &fingerprint, public_key)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "could not add SSH key"))?;
    Ok(private_response(
        (StatusCode::CREATED, Json(serde_json::json!({ "id": id }))).into_response(),
    ))
}

async fn remove(
    State(state): State<RepositoryState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = identify_writer(&state, &headers).await?;
    let id = id
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    if !state
        .store
        .delete_account_ssh_key(actor.id, credential, id)
        .await
        .map_err(unavailable)?
    {
        return Err(api_error(StatusCode::NOT_FOUND, "not found"));
    }
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn identify(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<(forged_store::Identity, write_auth::Credential), Response> {
    let denied = || api_error(StatusCode::UNAUTHORIZED, "not signed in");
    if headers.contains_key(header::AUTHORIZATION) {
        let bearer = write_auth::bearer_token(headers).ok_or_else(denied)?;
        let (actor, scopes) = state
            .store
            .token_identity(bearer)
            .await
            .map_err(unavailable)?
            .ok_or_else(denied)?;
        if !scopes.ssh {
            return Err(api_error(
                StatusCode::FORBIDDEN,
                "SSH key management requires account:ssh",
            ));
        }
        return Ok((actor, write_auth::Credential::Pat));
    }
    write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(denied)
}

async fn identify_writer<'a>(
    state: &RepositoryState,
    headers: &'a HeaderMap,
) -> Result<(forged_store::Identity, forged_store::AccountCredential<'a>), Response> {
    let (actor, credential) = identify(state, headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
    let proof = credential
        .account(headers)
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "not signed in"))?;
    Ok((actor, proof))
}

fn timestamp(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.to_utc().to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|_| "0001-01-01T00:00:00Z".into())
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("SSH key management unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "SSH key management unavailable",
    )
}
