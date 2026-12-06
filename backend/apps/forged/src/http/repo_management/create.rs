use std::net::SocketAddr;

use axum::{
    Json, Router,
    extract::{ConnectInfo, Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use forged_git::RepositoryProvisionError;
use forged_store::{AccountCredential, LoginContext, NewRepository, RepositoryCreationError};
use serde::Deserialize;

use crate::http::{api::RepositoryDto, api_error, private_response, read_json, write_auth};

use super::{RepositoryState, identify, unavailable};

const BODY_LIMIT: usize = 64 * 1024;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new().route("/api/repos", post(create))
}

#[derive(Default, Deserialize)]
struct CreateRequest {
    name: Option<String>,
    description: Option<String>,
    is_private: Option<bool>,
    owner: Option<String>,
}

async fn create(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = identify(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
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
    let input = read_json::<Option<CreateRequest>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let name = input.name.as_deref().unwrap_or_default().trim();
    if name.is_empty() {
        return Err(api_error(StatusCode::BAD_REQUEST, "name required"));
    }
    if !valid_repository_name(name) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid repo name"));
    }
    let name = name.to_owned();
    if input
        .owner
        .as_ref()
        .is_some_and(|owner| owner.contains('\0'))
        || input
            .description
            .as_ref()
            .is_some_and(|description| description.contains('\0'))
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid repository details",
        ));
    }
    let tracker = state.uploads.clone().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "repository creation unavailable",
        )
    })?;
    let root = state.repositories().to_owned();
    let layout = state.new_repository_layout;
    let operation = tracker.spawn(async move {
        let unauthorized = || {
            api_error(
                StatusCode::UNAUTHORIZED,
                "authorization changed; retry the request",
            )
        };
        let issuer = match credential {
            write_auth::Credential::Pat => {
                write_auth::bearer_token(&headers).map(AccountCredential::PersonalToken)
            }
            write_auth::Credential::Session => {
                write_auth::session_token(&headers).map(AccountCredential::BrowserSession)
            }
        }
        .ok_or_else(unauthorized)?;
        let pending = state
            .store
            .begin_repository_creation(
                actor.id,
                issuer,
                NewRepository {
                    name: &name,
                    namespace: input.owner.as_deref().unwrap_or_default(),
                    description: input.description.as_deref().unwrap_or_default(),
                    private: input.is_private,
                    request: LoginContext {
                        ip: &ip,
                        user_agent: &user_agent,
                    },
                },
                layout == forged_git::RepositoryLayout::Id,
            )
            .await
            .map_err(creation_error)?;
        let repo = pending.repository();
        let publication = forged_git::provision_repository(
            root,
            repo.namespace.clone(),
            repo.name.clone(),
            repo.id,
            layout,
        )
        .await
        .map_err(|error| match error {
            RepositoryProvisionError::ExistingDirectory => {
                api_error(StatusCode::CONFLICT, "repository directory already exists")
            }
            RepositoryProvisionError::Unavailable(error) => unavailable(error),
        })?;
        crate::repository_storage::commit_publication(pending, publication)
            .await
            .map_err(unavailable)
    });
    let repo = operation
        .await
        .map_err(|error| unavailable(error.into()))??;
    Ok(private_response(
        (StatusCode::CREATED, Json(RepositoryDto::summary(repo))).into_response(),
    ))
}

pub(super) fn valid_repository_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !matches!(name, "." | "..")
        && !name.to_ascii_lowercase().ends_with(".wiki")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

pub(super) fn creation_error(error: RepositoryCreationError) -> Response {
    use RepositoryCreationError::*;
    match error {
        NameTaken => api_error(
            StatusCode::CONFLICT,
            "a repository with that name already exists in this namespace",
        ),
        InvalidNamespace => api_error(
            StatusCode::BAD_REQUEST,
            "owner must be an organization you belong to or your own username",
        ),
        OrganizationAccess => api_error(
            StatusCode::FORBIDDEN,
            "you are not a member of this organization",
        ),
        OrganizationCreationDisabled => api_error(
            StatusCode::FORBIDDEN,
            "organization members cannot create repositories",
        ),
        OrganizationPrivateOnly => api_error(
            StatusCode::FORBIDDEN,
            "this organization requires private repositories",
        ),
        Unauthorized => api_error(
            StatusCode::UNAUTHORIZED,
            "authorization changed; retry the request",
        ),
        Maintenance => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        Unavailable(error) => unavailable(error),
    }
}
