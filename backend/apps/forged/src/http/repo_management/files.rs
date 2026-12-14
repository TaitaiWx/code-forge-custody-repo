use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{Method, StatusCode},
    response::{IntoResponse, Response},
    routing::{post, put},
};
use forged_git::{
    FileChange, FileChangeError, FileChangeRequest, PublicationError, valid_branch_name,
};
use forged_store::{
    AccountCredential, BranchWritePolicy, Identity, ReadableRepository, SecretProtectionMode,
};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    git_access::LOCK_TIMEOUT,
    http::{
        api_error,
        git_changes::{
            branch_write_error, check_storage, check_web_write_secrets,
            reconcile_candidate_storage, target_is_advertised_default,
        },
        private_response, read_json, write_auth,
    },
};

use super::{RepositoryState, identify, lock_write_policy, unavailable};

const MAX_BODY: usize = 25 << 20;

const WORKFLOW_PATH: &str = ".forge/workflow.yaml";
const WORKFLOW_STARTER: &str = r#"name: Verify source
on: [push, pull_request, workflow_dispatch]

jobs:
  verify-workflow:
    image: alpine:3.24
    steps:
      - name: Verify the checked-out workflow
        run: test -s .forge/workflow.yaml && cksum .forge/workflow.yaml
  verify-source-archive:
    needs: [verify-workflow]
    image: alpine:3.24
    steps:
      - name: Check that the source tree can be archived
        run: tar --exclude=.git -cf /dev/null .
"#;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/files",
            put(change).delete(change),
        )
        .route(
            "/api/repos/{owner}/{name}/init-workflow",
            post(scaffold_workflow),
        )
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct FileInput {
    branch: String,
    path: String,
    content: String,
    expected_commit: Option<String>,
    create_only: bool,
    message: String,
}

#[derive(Serialize)]
struct Changed {
    sha: String,
    branch: String,
}

async fn change(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    change_file(state, owner, name, request, false).await
}

async fn scaffold_workflow(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    change_file(state, owner, name, request, true).await
}

async fn change_file(
    state: RepositoryState,
    owner: String,
    name: String,
    request: Request,
    scaffold: bool,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, credential) = identify(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    if repo.is_archived || !repo.can_write {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "repository write access required",
        ));
    }
    let delete = request.method() == Method::DELETE;
    let input = if scaffold {
        FileInput {
            path: WORKFLOW_PATH.to_owned(),
            message: "Add starter CI workflow".to_owned(),
            ..FileInput::default()
        }
    } else {
        read_json::<FileInput>(request, MAX_BODY).await?
    };
    let writes = state
        .uploads
        .clone()
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "file writes unavailable"))?;
    writes
        .spawn(async move {
            let credential = credential
                .account(&headers)
                .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "authorization changed"))?;
            let edit = if scaffold {
                FileChange::Create(WORKFLOW_STARTER)
            } else if delete {
                FileChange::Delete
            } else if input.create_only {
                FileChange::Create(&input.content)
            } else {
                FileChange::Write(&input.content)
            };
            let repo_id = repo.id;
            let changed = apply(&state, repo, &actor, credential, &input, edit).await?;
            let response = if scaffold {
                let detail = json!({"branch": changed.branch, "sha": changed.sha});
                if let Err(error) = state
                    .store
                    .record_repository_activity(
                        repo_id,
                        actor.id,
                        "repo.workflow_scaffold",
                        &detail,
                    )
                    .await
                {
                    eprintln!("could not record workflow scaffold activity: {error:#}");
                }
                (
                    StatusCode::CREATED,
                    Json(json!({
                        "sha": changed.sha,
                        "branch": changed.branch,
                        "file": WORKFLOW_PATH,
                    })),
                )
                    .into_response()
            } else {
                Json(changed).into_response()
            };
            Ok(private_response(response))
        })
        .await
        .map_err(|error| unavailable(error.into()))?
}

async fn apply(
    state: &RepositoryState,
    repo: ReadableRepository,
    actor: &Identity,
    credential: AccountCredential<'_>,
    input: &FileInput,
    edit: FileChange<'_>,
) -> Result<Changed, Response> {
    let _queue = lock_write_policy(state, repo.id).await?;
    let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
    if repo.is_archived || !repo.can_write {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "repository write access required",
        ));
    }
    let branch = if input.branch.is_empty() {
        repo.default_branch.as_str()
    } else {
        input.branch.as_str()
    };
    if !valid_branch_name(branch) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid branch"));
    }
    let before = git
        .resolve_branch_commit(branch)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| {
            if matches!(edit, FileChange::Create(_)) && !input.create_only {
                api_error(
                    StatusCode::CONFLICT,
                    "initialize the default branch before adding a workflow",
                )
            } else {
                api_error(StatusCode::BAD_REQUEST, "branch not found")
            }
        })?;
    if input
        .expected_commit
        .as_ref()
        .is_some_and(|expected| expected != &before)
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "branch changed since file was opened",
        ));
    }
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
    let advertised_default = target_is_advertised_default(&git, branch)
        .await
        .map_err(unavailable)?;
    state
        .store
        .preflight_branch_write(&repo, actor, branch, advertised_default, approval_root)
        .await
        .map_err(branch_write_error)?;
    let secret_mode = state
        .store
        .repo_secret_protection(repo.id)
        .await
        .map_err(unavailable)?;
    let mut candidate = git
        .prepare_file_change(FileChangeRequest {
            before: &before,
            path: &input.path,
            edit,
            author_name: &actor.username,
            author_email: &actor.email,
            message: &input.message,
        })
        .await
        .map_err(candidate_error)?;
    if secret_mode != SecretProtectionMode::Disabled {
        let (prepared, scan) = tokio::task::spawn_blocking(move || {
            let scan = candidate.scan_content();
            (candidate, scan)
        })
        .await
        .map_err(|error| unavailable(error.into()))?;
        candidate = prepared;
        check_web_write_secrets(state, repo.id, &actor.username, secret_mode, scan).await?;
    }
    let storage = check_storage(state, repo.id, git.as_ref()).await?;
    let sha = candidate.oid().to_owned();
    let result = async {
        let executable = std::env::current_exe()
            .context("find the Git journal hook")
            .map_err(unavailable)?;
        let reservation = state
            .store
            .reserve_branch_write(
                &repo,
                actor,
                credential,
                BranchWritePolicy {
                    branch,
                    advertised_default,
                    approval_root,
                    secret_mode,
                    storage,
                },
            )
            .await
            .map_err(branch_write_error)?;
        candidate.promote().await.map_err(unavailable)?;
        git.publish_branch_update(&executable, &actor.username, branch, &before, &sha)
            .await
            .map_err(publish_error)?;
        if let Err(error) = reservation.finish().await {
            eprintln!(
                "could not close authorization after publishing file change {sha}: {error:#}"
            );
        }
        Ok(Changed {
            sha,
            branch: branch.to_owned(),
        })
    }
    .await;
    drop(candidate);
    reconcile_candidate_storage(state, repo.id, git.as_ref(), storage).await;
    result
}

fn candidate_error(error: anyhow::Error) -> Response {
    use FileChangeError::*;
    match error.downcast_ref::<FileChangeError>() {
        Some(InvalidPath) => api_error(StatusCode::BAD_REQUEST, "invalid file path"),
        Some(InvalidMessage) => api_error(StatusCode::BAD_REQUEST, "invalid commit message"),
        Some(PathConflict) => api_error(
            StatusCode::BAD_REQUEST,
            "path conflicts with an existing entry",
        ),
        Some(FileAlreadyExists) => api_error(StatusCode::CONFLICT, "file already exists"),
        Some(FileUnavailable) => api_error(StatusCode::BAD_REQUEST, "file not found"),
        Some(EmptyTree) => api_error(StatusCode::BAD_REQUEST, "cannot delete the final file"),
        Some(Limit) => api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "file change exceeds processing limits",
        ),
        Some(Busy) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "repository edit capacity is in use",
        ),
        None => unavailable(error),
    }
}

fn publish_error(error: anyhow::Error) -> Response {
    match error.downcast_ref::<PublicationError>() {
        Some(PublicationError::RefChanged | PublicationError::NotFastForward) => {
            api_error(StatusCode::CONFLICT, "branch changed; reload and retry")
        }
        Some(PublicationError::OutcomeUnknown { .. }) => {
            eprintln!("file change publication is pending: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "file change outcome is pending journal recovery",
            )
        }
        _ => unavailable(error),
    }
}
