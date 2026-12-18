use std::path::Path;

use anyhow::Context;
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use forged_git::{PushSecretScan, ReadRepository};
use forged_store::{
    BranchWriteError, MergeStorageAdmission, PipelineControlError, SecretProtectionMode,
};

use crate::repository_storage::repository_bytes;

use super::{api_error, private_response, repository::RepositoryState};

pub(super) async fn reconcile_candidate_storage(
    state: &RepositoryState,
    repo_id: i64,
    path: &Path,
    storage: MergeStorageAdmission,
) {
    let Some(charge) = storage.staged_size else {
        return;
    };
    let corrected = async {
        let bytes = measure_repository(path).await?;
        state
            .store
            .reconcile_repository_size(repo_id, charge, bytes)
            .await
    }
    .await;
    if let Err(error) = corrected {
        eprintln!("could not reconcile Git storage for repository {repo_id}: {error:#}");
    }
}

pub(super) async fn check_storage(
    state: &RepositoryState,
    repo_id: i64,
    path: &Path,
) -> Result<MergeStorageAdmission, Response> {
    let limit = state
        .store
        .merge_git_storage_limit(repo_id)
        .await
        .map_err(unavailable)?;
    check_storage_limit(state, repo_id, path, limit).await
}

pub(super) async fn check_storage_limit(
    state: &RepositoryState,
    repo_id: i64,
    path: &Path,
    limit: i64,
) -> Result<MergeStorageAdmission, Response> {
    if limit <= 0 {
        return Ok(MergeStorageAdmission {
            limit,
            staged_size: None,
        });
    }
    let bytes = measure_repository(path).await.map_err(unavailable)?;
    match state
        .store
        .admit_merge_git_storage(repo_id, bytes, limit)
        .await
        .map_err(unavailable)?
    {
        Some(true) => Ok(MergeStorageAdmission {
            limit,
            staged_size: Some(bytes),
        }),
        Some(false) => Err(api_error(
            StatusCode::INSUFFICIENT_STORAGE,
            "storage quota exceeded",
        )),
        None => Err(api_error(
            StatusCode::CONFLICT,
            "storage quota changed; reload and retry",
        )),
    }
}

async fn measure_repository(path: &Path) -> anyhow::Result<i64> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || repository_bytes(&path))
        .await
        .context("join Git storage accounting")?
}

pub(super) async fn require_clean_scan(
    state: &RepositoryState,
    repo_id: i64,
    pusher: &str,
    mode: SecretProtectionMode,
    result: PushSecretScan,
) -> Result<(), Response> {
    if result.complete() && !result.has_findings() {
        return Ok(());
    }
    let blocked = mode == SecretProtectionMode::Block;
    let detail = result
        .audit_detail_for(blocked, "web")
        .map_err(unavailable)?;
    state
        .store
        .record_push_secret_scan(repo_id, pusher, &detail)
        .await
        .map_err(unavailable)?;
    if blocked {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "secret protection blocked the change",
        ));
    }
    Ok(())
}

pub(super) async fn check_web_write_secrets(
    state: &RepositoryState,
    repo_id: i64,
    pusher: &str,
    mode: SecretProtectionMode,
    scan: PushSecretScan,
) -> Result<(), Response> {
    let finding = scan.alert();
    require_clean_scan(state, repo_id, pusher, mode, scan).await.map_err(|response| {
        if response.status() != StatusCode::FORBIDDEN {
            return response;
        }
        let Some(finding) = finding else {
            return api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "secret push protection could not finish scanning",
            );
        };
        private_response(
            (
                StatusCode::UNPROCESSABLE_ENTITY,
                Json(serde_json::json!({"error": format!("secret push protection blocked the change: {finding}")})),
            ).into_response(),
        )
    })
}

pub(super) async fn target_is_advertised_default(
    git: &ReadRepository,
    branch: &str,
) -> anyhow::Result<bool> {
    let (status, result) = git
        .read_output(&["symbolic-ref", "--quiet", "HEAD"])
        .await?;
    match status.code() {
        Some(0) => Ok(std::str::from_utf8(&result)?.trim_end() == format!("refs/heads/{branch}")),
        Some(1) => Ok(false),
        _ => anyhow::bail!("could not read the advertised default branch"),
    }
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("repository Git write unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "repository write unavailable",
    )
}

pub(super) fn branch_write_error(error: BranchWriteError) -> Response {
    use BranchWriteError::*;
    match error {
        Repository(PipelineControlError::RepositoryNotFound) => {
            api_error(StatusCode::NOT_FOUND, "repo not found")
        }
        Repository(PipelineControlError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, "repository write access required")
        }
        Repository(PipelineControlError::Maintenance(message)) => private_response(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": message})),
            )
                .into_response(),
        ),
        Repository(PipelineControlError::RepositoryChanged) | PolicyChanged => api_error(
            StatusCode::CONFLICT,
            "repository or branch policy changed; reload and retry",
        ),
        CredentialChanged => api_error(
            StatusCode::UNAUTHORIZED,
            "authorization changed; retry the request",
        ),
        RequiresQueue => api_error(
            StatusCode::CONFLICT,
            "target branch requires the merge queue",
        ),
        RequiresReview(reason) => api_error(StatusCode::FORBIDDEN, reason),
        DefaultBranchGoverned => api_error(
            StatusCode::CONFLICT,
            "the default branch is governed by an organization approval rule",
        ),
        Repository(PipelineControlError::Unavailable(error)) | Unavailable(error) => {
            unavailable(error)
        }
        error => {
            eprintln!("branch write unavailable: {error:?}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "repository write unavailable",
            )
        }
    }
}
