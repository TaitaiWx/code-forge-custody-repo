use anyhow::{Result, anyhow};
use forged_git::{MergeCandidateError, PublicationError, ReadRepository, scan_push_secrets};
use forged_store::{
    MergeQueueError, MergeQueueWork, PipelineControlError, QueueTerminal, SecretProtectionMode,
};

use super::{RepositoryState, ReviewContext, finish};
use crate::http::git_changes::require_clean_scan;
use crate::http::pull_requests::codeowners::requirements_for_result;

pub(super) async fn review_requirements(
    state: &RepositoryState,
    review: &ReviewContext<'_>,
    git: &ReadRepository,
    result: &str,
) -> Result<Option<forged_store::CodeownerRequirements>, MergeQueueError> {
    let protection = state
        .store
        .merge_review_protection(review.repo.id, &review.entry.target_branch)
        .await?;
    if protection.require_codeowner_review {
        return requirements_for_result(git, review.base, result)
            .await
            .map(Some)
            .map_err(|_| {
                MergeQueueError::MergeBlocked(
                    "could not verify CODEOWNERS for merge candidate".into(),
                )
            });
    }
    Ok(None)
}

pub(super) async fn scan_candidate(
    state: &RepositoryState,
    review: &ReviewContext<'_>,
    mode: SecretProtectionMode,
    result: &str,
    quarantine: Option<&std::path::Path>,
) -> Result<(), axum::response::Response> {
    if mode == SecretProtectionMode::Disabled {
        return Ok(());
    }
    let scanned = scan_push_secrets(
        state.repositories(),
        review.git.as_ref(),
        quarantine,
        &[result.into()],
    )
    .await;
    require_clean_scan(state, review.repo.id, &review.actor.username, mode, scanned).await
}

pub(super) async fn handle_store(
    state: &RepositoryState,
    entry: &MergeQueueWork,
    error: MergeQueueError,
) -> Result<()> {
    match error {
        MergeQueueError::MergeBlocked(reason) => {
            finish(state, entry, QueueTerminal::Failed, &reason).await
        }
        MergeQueueError::Repository(PipelineControlError::Forbidden) => {
            finish(
                state,
                entry,
                QueueTerminal::Canceled,
                "repository or queued user is no longer eligible",
            )
            .await
        }
        MergeQueueError::QueueChanged
        | MergeQueueError::NotReady
        | MergeQueueError::AlreadyPublished => Ok(()),
        error => Err(anyhow!("could not advance queued merge: {error:?}")),
    }
}

pub(super) async fn handle_git(
    state: &RepositoryState,
    entry: &MergeQueueWork,
    error: anyhow::Error,
) -> Result<()> {
    if let Some(MergeCandidateError::Conflict) = error.downcast_ref() {
        return finish(
            state,
            entry,
            QueueTerminal::Failed,
            "source and current target have a merge conflict",
        )
        .await;
    }
    if let Some(PublicationError::CandidateChanged) = error.downcast_ref() {
        return finish(
            state,
            entry,
            QueueTerminal::Failed,
            "validation candidate ref changed; requeue to run checks on a new candidate",
        )
        .await;
    }
    if matches!(
        error.downcast_ref(),
        Some(
            MergeCandidateError::Busy
                | MergeCandidateError::CustomDriver
                | MergeCandidateError::Limit
        )
    ) || matches!(
        error.downcast_ref(),
        Some(PublicationError::RefChanged | PublicationError::OutcomeUnknown { .. })
    ) {
        return Ok(());
    }
    Err(error)
}

pub(super) async fn handle_policy(
    state: &RepositoryState,
    entry: &MergeQueueWork,
    response: axum::response::Response,
) -> Result<()> {
    use axum::http::StatusCode;
    match response.status() {
        StatusCode::FORBIDDEN => {
            finish(
                state,
                entry,
                QueueTerminal::Failed,
                "secret protection blocked the merge candidate",
            )
            .await
        }
        StatusCode::INSUFFICIENT_STORAGE => {
            finish(
                state,
                entry,
                QueueTerminal::Failed,
                "storage quota exceeded",
            )
            .await
        }
        status if status.is_server_error() => Err(anyhow!(
            "candidate storage or scan policy is unavailable ({status})"
        )),
        _ => Ok(()),
    }
}
