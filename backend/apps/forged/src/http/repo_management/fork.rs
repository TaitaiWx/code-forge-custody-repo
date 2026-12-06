use std::net::SocketAddr;

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{ConnectInfo, Path, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_git::RepositoryProvisionError;
use forged_store::{AccountCredential, LoginContext, RepoRead, RepositoryForkError};
use serde::Deserialize;

use crate::http::{api::RepositoryDto, api_error, private_response, write_auth};

use super::{
    RepositoryState,
    create::{creation_error, valid_repository_name},
    identify, unavailable,
};

const BODY_LIMIT: usize = 64 * 1024;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/fork", post(fork))
        .route("/api/repos/{owner}/{name}/fork-sources", get(sources))
}

#[derive(Default, Deserialize)]
struct ForkRequest {
    name: Option<String>,
}

async fn sources(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: axum::http::HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = super::authorize_read(&state, &headers, &owner, &name).await?;
    let options = state
        .store
        .list_fork_sources(repo.id, actor.id)
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(options).into_response()))
}

async fn fork(
    State(state): State<RepositoryState>,
    Path((owner, source_name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = identify(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
    let source = state
        .lookup(&owner, &source_name, Some(actor.id), false)
        .await?;
    if source.namespace == actor.username {
        return Err(fork_error(RepositoryForkError::OwnRepository));
    }

    let ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| peer.ip().to_canonical().to_string())
        .unwrap_or_default();
    let user_agent: String = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(1024)
        .collect();
    let invalid = || api_error(StatusCode::BAD_REQUEST, "invalid JSON");
    let body = to_bytes(request.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| invalid())?;
    let requested = if body.iter().all(u8::is_ascii_whitespace) {
        ForkRequest::default()
    } else {
        serde_json::from_slice::<Option<ForkRequest>>(&body)
            .map_err(|_| invalid())?
            .unwrap_or_default()
    };
    let name = requested
        .name
        .as_deref()
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or(&source.name)
        .to_owned();
    if !valid_repository_name(&name) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid name"));
    }
    if matches!(
        state
            .store
            .read_repository(&actor.username, &name, Some(actor.id))
            .await
            .map_err(unavailable)?,
        RepoRead::Allowed(_)
    ) {
        return Err(api_error(
            StatusCode::CONFLICT,
            "you already have a repo with that name",
        ));
    }
    let tracker = state.uploads.clone().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "repository fork unavailable",
        )
    })?;
    let operation = tracker.spawn(async move {
        let issuer = match credential {
            write_auth::Credential::Pat => {
                write_auth::bearer_token(&headers).map(AccountCredential::PersonalToken)
            }
            write_auth::Credential::Session => {
                write_auth::session_token(&headers).map(AccountCredential::BrowserSession)
            }
        }
        .ok_or_else(|| {
            api_error(
                StatusCode::UNAUTHORIZED,
                "authorization changed; retry the request",
            )
        })?;
        let (source, git) = state.open_authorized(source, Some(actor.id), false).await?;
        let layout = state.new_repository_layout;
        let prepared = forged_git::stage_repository_fork(
            &git,
            state.repositories(),
            &actor.username,
            &name,
            &source.default_branch,
            layout,
        )
        .await
        .map_err(provision_error)?;
        let publication_lock = prepared
            .try_lock_publication()
            .map_err(unavailable)?
            .ok_or_else(|| {
                api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "repository backup is in progress",
                )
            })?;
        let mut pending = state
            .store
            .begin_repository_fork(
                &source,
                actor.id,
                issuer,
                &name,
                LoginContext {
                    ip: &ip,
                    user_agent: &user_agent,
                },
                layout == forged_git::RepositoryLayout::Id,
            )
            .await
            .map_err(fork_error)?;
        let repo = pending.repository();
        if repo.namespace != actor.username {
            return Err(fork_error(RepositoryForkError::Changed));
        }
        let id = repo.id;
        let bytes = prepared.size_bytes(id).map_err(unavailable)?;
        if !pending
            .admit_git_storage(bytes)
            .await
            .map_err(unavailable)?
        {
            return Err(api_error(
                StatusCode::INSUFFICIENT_STORAGE,
                "storage quota exceeded",
            ));
        }
        let publication = prepared
            .publish(id, publication_lock)
            .await
            .map_err(provision_error)?;
        let result = crate::repository_storage::commit_publication(pending, publication)
            .await
            .map_err(unavailable);
        drop(git);
        result
    });
    let repo = operation
        .await
        .map_err(|error| unavailable(error.into()))??;
    Ok(private_response(
        (StatusCode::CREATED, Json(RepositoryDto::summary(repo))).into_response(),
    ))
}

fn provision_error(error: RepositoryProvisionError) -> Response {
    match error {
        RepositoryProvisionError::ExistingDirectory => {
            api_error(StatusCode::CONFLICT, "repository directory already exists")
        }
        RepositoryProvisionError::Unavailable(error) => unavailable(error),
    }
}

fn fork_error(error: RepositoryForkError) -> Response {
    match error {
        RepositoryForkError::NotFound => {
            api_error(StatusCode::NOT_FOUND, "source repository not found")
        }
        RepositoryForkError::Forbidden => api_error(StatusCode::FORBIDDEN, "forbidden"),
        RepositoryForkError::Changed => {
            api_error(StatusCode::CONFLICT, "repository changed; reload and retry")
        }
        RepositoryForkError::OwnRepository => api_error(
            StatusCode::BAD_REQUEST,
            "cannot fork your own repo into the same namespace",
        ),
        RepositoryForkError::Create(error) => creation_error(error),
    }
}
