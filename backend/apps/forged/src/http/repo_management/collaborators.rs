use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use forged_store::{CollaboratorChangeError, PipelineControlError};
use serde::Deserialize;

use crate::http::{api::RepositoryDto, api_error, private_response, read_json};

use super::{
    RepositoryState, authorize_admin_write, authorize_read, identify, lock_write_policy,
    mutation_error, unavailable,
};

const COLLABORATOR_BODY_LIMIT: usize = 1 << 20;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos", get(list_repositories))
        .route(
            "/api/repos/{owner}/{name}/collaborators",
            get(list_collaborators).post(add_collaborator),
        )
        .route(
            "/api/repos/{owner}/{name}/collaborators/{user_id}",
            delete(remove_collaborator),
        )
}

async fn list_repositories(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let repositories = state
        .store
        .visible_repositories(actor.id)
        .await
        .map_err(unavailable)?
        .into_iter()
        .map(RepositoryDto::summary)
        .collect::<Vec<_>>();
    Ok(private_response(Json(repositories).into_response()))
}

async fn list_collaborators(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, actor) = authorize_read(&state, &headers, &owner, &name).await?;
    let collaborators = state
        .store
        .repository_collaborators(&repository, actor.id)
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(collaborators).into_response()))
}

#[derive(Default, Deserialize)]
struct AddCollaborator {
    username: Option<String>,
    perm: Option<String>,
    permission: Option<String>,
    role: Option<String>,
}

impl AddCollaborator {
    fn effective_permission(&self) -> Option<&'static str> {
        let permission = [&self.perm, &self.permission, &self.role]
            .into_iter()
            .filter_map(Option::as_deref)
            .map(str::trim)
            .find(|value| !value.is_empty())
            .unwrap_or_default()
            .to_ascii_lowercase();
        match permission.as_str() {
            "read" | "reader" | "pull" | "viewer" => Some("read"),
            "" | "write" | "writer" | "push" | "developer" | "triage" => Some("write"),
            "admin" | "maintain" | "maintainer" => Some("admin"),
            _ => None,
        }
    }
}

async fn add_collaborator(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repository, actor) =
        authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let payload: Option<AddCollaborator> = read_json(request, COLLABORATOR_BODY_LIMIT).await?;
    let payload = payload.unwrap_or_default();
    let _policy = lock_write_policy(&state, repository.id)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not lock repository access",
            )
        })?;
    let collaborator = state
        .store
        .set_repository_collaborator(
            &repository,
            &actor,
            payload.username.as_deref().unwrap_or_default().trim(),
            payload.effective_permission(),
        )
        .await
        .map_err(collaborator_error)?;
    Ok(private_response(
        (StatusCode::CREATED, Json(collaborator)).into_response(),
    ))
}

async fn remove_collaborator(
    State(state): State<RepositoryState>,
    Path((owner, name, user_id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, actor) = authorize_admin_write(&state, &headers, &owner, &name).await?;
    let user_id = user_id
        .parse::<i64>()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid user_id"))?;
    let _policy = lock_write_policy(&state, repository.id)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not lock repository access",
            )
        })?;
    state
        .store
        .remove_repository_collaborator(&repository, &actor, user_id)
        .await
        .map_err(collaborator_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

fn collaborator_error(error: CollaboratorChangeError) -> Response {
    match error {
        CollaboratorChangeError::UserNotFound => api_error(StatusCode::NOT_FOUND, "user not found"),
        CollaboratorChangeError::OwnerImplicit => {
            api_error(StatusCode::BAD_REQUEST, "owner is implicit")
        }
        CollaboratorChangeError::InvalidPermission => api_error(
            StatusCode::BAD_REQUEST,
            "invalid permission: must be 'read', 'write', or 'admin'",
        ),
        CollaboratorChangeError::CollaboratorNotFound => {
            api_error(StatusCode::NOT_FOUND, "not a collaborator")
        }
        CollaboratorChangeError::Repository(PipelineControlError::RepositoryNotFound) => {
            mutation_error(PipelineControlError::RepositoryChanged)
        }
        CollaboratorChangeError::Repository(error) => mutation_error(error),
    }
}
