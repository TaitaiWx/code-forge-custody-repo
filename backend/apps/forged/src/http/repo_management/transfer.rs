use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use forged_git::RepositoryMoveError;
use forged_store::{AccountCredential, RepositoryTransferError};
use serde::Deserialize;

use crate::{git_access::LOCK_TIMEOUT, repository_transfer::transfer_pending};

use super::super::{api::RepositoryDto, api_error, private_response, read_json, write_auth};
use super::{
    RepositoryState, identify, lock_write_policy, mutation_error, require_admin,
    settings::{AuditMetadata, lock_location},
};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new().route("/api/repos/{owner}/{name}/transfer", post(transfer))
}

#[derive(Deserialize)]
struct TransferRequest {
    new_owner: String,
}

async fn transfer(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = identify(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
    let source = state.lookup(&owner, &name, Some(actor.id), false).await?;
    require_admin(&state, source.id, actor.id).await?;
    let audit = AuditMetadata::from_request(&request);
    let destination = read_json::<TransferRequest>(request, 8192).await?.new_owner;
    if destination.is_empty() || destination.contains('\0') || destination.len() > 1024 {
        return Err(transfer_error(RepositoryTransferError::UnknownNamespace));
    }
    let tasks = state.uploads.clone().ok_or_else(transfer_unavailable)?;
    tasks
        .spawn(async move {
            let id = source.id;
            let _queue = lock_write_policy(&state, id).await?;
            let _location = lock_location(&state, id).await?;
            let root = state.repositories().to_owned();
            let _snapshot = forged_git::try_lock_repository_publications(&root)
                .map_err(log_unavailable)?
                .ok_or_else(|| {
                    api_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "repository backup is in progress",
                    )
                })?;
            if forged_git::repository_transfer_pending(&root, id).map_err(log_unavailable)? {
                return Err(recovery_pending());
            }
            let approval_root = state
                .store
                .push_approval_root(id)
                .await
                .map_err(log_unavailable)?;
            let _approval = if let Some(organization) = approval_root {
                Some(
                    forged_git::lock_repository_approval_policy(&root, organization, LOCK_TIMEOUT)
                        .await
                        .map_err(|_| {
                            api_error(
                                StatusCode::SERVICE_UNAVAILABLE,
                                "could not lock organization approval policy",
                            )
                        })?,
                )
            } else {
                None
            };
            let credential = match credential {
                write_auth::Credential::Pat => {
                    write_auth::bearer_token(&headers).map(AccountCredential::PersonalToken)
                }
                write_auth::Credential::Session => {
                    write_auth::session_token(&headers).map(AccountCredential::BrowserSession)
                }
            }
            .ok_or_else(|| transfer_error(RepositoryTransferError::Unauthorized))?;
            let pending = state
                .store
                .prepare_repository_transfer(
                    &source,
                    &destination,
                    approval_root,
                    credential,
                    &audit.for_actor(&actor),
                )
                .await
                .map_err(transfer_error)?;
            let repo = transfer_pending(
                &state.store,
                &root,
                id,
                &source.namespace,
                &source.name,
                pending,
            )
            .await
            .map_err(|error| match error {
                RepositoryMoveError::DestinationExists => {
                    transfer_error(RepositoryTransferError::NameTaken)
                }
                RepositoryMoveError::RecoveryPending => recovery_pending(),
                RepositoryMoveError::Unavailable(error) => log_unavailable(error),
            })?;

            Ok(private_response(
                Json(RepositoryDto::summary(repo)).into_response(),
            ))
        })
        .await
        .context("join transfer operation")
        .map_err(log_unavailable)?
}

fn transfer_error(error: RepositoryTransferError) -> Response {
    use RepositoryTransferError::*;
    let (status, message) = match error {
        Repository(error) => return mutation_error(error),
        UnknownNamespace => (StatusCode::NOT_FOUND, "namespace not found"),
        Unauthorized => (
            StatusCode::UNAUTHORIZED,
            "authorization changed; retry the request",
        ),
        DestinationForbidden => (
            StatusCode::FORBIDDEN,
            "you are not a member of the destination organization",
        ),
        DestinationPrivateOnly => (
            StatusCode::FORBIDDEN,
            "the destination organization does not allow public repositories",
        ),
        NameTaken => (
            StatusCode::CONFLICT,
            "destination already has a repository with that name",
        ),
        WikiCollision => (
            StatusCode::CONFLICT,
            "the destination Wiki path belongs to another repository",
        ),
        ApprovalPolicy => (
            StatusCode::FORBIDDEN,
            "transferring outside an approval policy requires an administrator of the group that set it",
        ),
        ActivePipelines => (
            StatusCode::CONFLICT,
            "finish or cancel active CI pipelines before moving the repository to another workspace",
        ),
        ActiveUploads => (
            StatusCode::CONFLICT,
            "finish active uploads before transferring the repository",
        ),
        Quota => (StatusCode::INSUFFICIENT_STORAGE, "storage quota exceeded"),
        Unavailable(error) => return log_unavailable(error),
    };
    api_error(status, message)
}

fn recovery_pending() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "a previous repository transfer requires recovery",
    )
}

fn log_unavailable(error: anyhow::Error) -> Response {
    eprintln!("repository transfer unavailable: {error:#}");
    transfer_unavailable()
}

fn transfer_unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "could not transfer repository",
    )
}
