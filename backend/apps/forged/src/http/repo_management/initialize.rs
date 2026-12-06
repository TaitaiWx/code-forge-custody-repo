use anyhow::Context;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use forged_git::{FileChangeError, PublicationError, RecordedInitialization, valid_branch_name};
use forged_store::{
    AccountCredential, BranchWritePolicy, Identity, InitialBranchEffect, ReadableRepository,
    SecretProtectionMode,
};
use serde::Deserialize;
use serde_json::json;

use crate::{
    git_access::LOCK_TIMEOUT,
    http::{
        api_error,
        git_changes::{
            branch_write_error, check_storage, check_web_write_secrets, reconcile_candidate_storage,
        },
        private_response, write_auth,
    },
};

use super::{RepositoryState, identify, lock_write_policy, unavailable};

const MAX_BODY_BYTES: usize = 25 << 20;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new().route("/api/repos/{owner}/{name}/init", post(initialize))
}

#[derive(Default, Deserialize)]
struct ReadmeRequest {
    filename: Option<String>,
    content: Option<String>,
    message: Option<String>,
    branch: Option<String>,
}

async fn initialize(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = identify(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    require_write(&repo)?;
    let input = to_bytes(request.into_body(), MAX_BODY_BYTES)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::BAD_REQUEST,
                "could not read initial commit request",
            )
        })?;
    let input = if input.iter().all(u8::is_ascii_whitespace) {
        ReadmeRequest::default()
    } else {
        serde_json::from_slice::<Option<ReadmeRequest>>(&input)
            .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON"))?
            .unwrap_or_default()
    };
    let writes = state.uploads.clone().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "repository writes unavailable",
        )
    })?;
    writes
        .spawn(async move {
            let credential = credential
                .account(&headers)
                .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "authorization changed"))?;
            apply(&state, repo, &actor, credential, input).await
        })
        .await
        .map_err(|error| unavailable(error.into()))?
}

async fn apply(
    state: &RepositoryState,
    repo: ReadableRepository,
    actor: &Identity,
    credential: AccountCredential<'_>,
    input: ReadmeRequest,
) -> Result<Response, Response> {
    let _queue = lock_write_policy(state, repo.id).await?;
    let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
    require_write(&repo)?;
    if !git.has_no_branches().await.map_err(unavailable)? {
        return Err(already_initialized());
    }
    let branch = provided(input.branch).unwrap_or_else(|| repo.default_branch.clone());
    if !valid_branch_name(&branch) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid branch"));
    }
    let filename = provided(input.filename).unwrap_or_else(|| "README.md".to_owned());
    if filename.contains("..") {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid file path"));
    }
    let content = provided(input.content)
        .unwrap_or_else(|| format!("# {}\n\n{}\n", repo.name, repo.description));
    let message = provided(input.message).unwrap_or_else(|| "Initial commit".to_owned());

    let approval_root = state
        .store
        .push_approval_root(repo.id)
        .await
        .map_err(unavailable)?;
    let _approval = if let Some(root) = approval_root {
        Some(
            forged_git::lock_repository_approval_policy(state.repositories(), root, LOCK_TIMEOUT)
                .await
                .map_err(unavailable)?,
        )
    } else {
        None
    };
    state
        .store
        .preflight_initial_branch(&repo, actor, &branch, approval_root)
        .await
        .map_err(branch_write_error)?;
    let secret_mode = state
        .store
        .repo_secret_protection(repo.id)
        .await
        .map_err(unavailable)?;
    let mut candidate = git
        .prepare_initial_commit(
            &[(&filename, &content)],
            &actor.username,
            &actor.email,
            &message,
        )
        .await
        .map_err(initial_commit_error)?;
    let sha = candidate.oid().to_owned();
    if secret_mode != SecretProtectionMode::Disabled {
        let scan = forged_git::scan_push_secrets(
            state.repositories(),
            git.as_ref(),
            Some(candidate.quarantine()),
            std::slice::from_ref(&sha),
        )
        .await;
        check_web_write_secrets(state, repo.id, &actor.username, secret_mode, scan).await?;
    }
    let storage = check_storage(state, repo.id, git.as_ref()).await?;
    let publication = async {
        let executable = std::env::current_exe()
            .context("find the Git journal hook")
            .map_err(unavailable)?;
        let reservation = state
            .store
            .reserve_initial_branch(
                &repo,
                actor,
                credential,
                BranchWritePolicy {
                    branch: &branch,
                    advertised_default: true,
                    approval_root,
                    secret_mode,
                    storage,
                },
            )
            .await
            .map_err(branch_write_error)?;
        candidate.promote().await.map_err(unavailable)?;
        let event = git
            .publish_repository_initialization(
                &executable,
                &actor.username,
                &branch,
                &sha,
                RecordedInitialization {
                    previous_default: repo.default_branch.clone(),
                    filename: filename.clone(),
                },
            )
            .await
            .map_err(|error| {
                if matches!(
                    error.downcast_ref::<PublicationError>(),
                    Some(PublicationError::RefChanged)
                ) {
                    already_initialized()
                } else {
                    unavailable(error)
                }
            })?;
        reservation
            .finish_initialization(
                InitialBranchEffect {
                    event: &event.id,
                    repo: repo.id,
                    previous_default: &repo.default_branch,
                    branch: &branch,
                    sha: &sha,
                    filename: &filename,
                    actor: Some(actor.id),
                    at: event.at,
                },
                true,
            )
            .await
            .map_err(unavailable)?;
        git.advertise_initialized_branch(&branch)
            .await
            .map_err(unavailable)?;
        Ok::<(), Response>(())
    }
    .await;
    drop(candidate);
    reconcile_candidate_storage(state, repo.id, git.as_ref(), storage).await;
    publication?;

    let result = json!({"sha": sha, "branch": branch, "file": filename});
    Ok(private_response(
        (StatusCode::CREATED, Json(result)).into_response(),
    ))
}

fn provided(value: Option<String>) -> Option<String> {
    value.filter(|value| !value.is_empty())
}

fn require_write(repo: &ReadableRepository) -> Result<(), Response> {
    if repo.is_archived || !repo.can_write {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "repository write access required",
        ));
    }
    Ok(())
}

fn already_initialized() -> Response {
    api_error(StatusCode::CONFLICT, "repo is not empty")
}

fn initial_commit_error(error: anyhow::Error) -> Response {
    match error.downcast_ref::<FileChangeError>() {
        Some(FileChangeError::InvalidPath) => {
            api_error(StatusCode::BAD_REQUEST, "invalid file path")
        }
        Some(FileChangeError::InvalidMessage) => {
            api_error(StatusCode::BAD_REQUEST, "invalid commit message")
        }
        Some(FileChangeError::Limit) => api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "initial commit exceeds processing limits",
        ),
        Some(FileChangeError::Busy) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "initial commit capacity is in use",
        ),
        _ => unavailable(error),
    }
}
