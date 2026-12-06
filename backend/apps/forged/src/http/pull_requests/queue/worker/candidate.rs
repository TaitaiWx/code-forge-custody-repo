use anyhow::{Context, Result};
use forged_git::{QueueCandidateRequest, scan_commit_message};
use forged_store::{QueueTerminal, QueueValidationPlan, SecretProtectionMode};

use crate::push_ci::{MergeQueueWorkflow, plan_merge_queue_workflow};

use super::{
    RepositoryState, ReviewContext, finish,
    policy::{handle_git, handle_policy, handle_store, review_requirements, scan_candidate},
    timestamp,
};
use crate::http::git_changes::{check_storage, reconcile_candidate_storage, require_clean_scan};

pub(super) async fn start_candidate(
    state: &RepositoryState,
    review: &ReviewContext<'_>,
) -> Result<()> {
    let entry = review.entry;
    if review.base == entry.head_sha {
        return finish(
            state,
            entry,
            QueueTerminal::Failed,
            "the source commit is already the target tip",
        )
        .await;
    }
    let workflow = match plan_merge_queue_workflow(
        review.git,
        review.base,
        &review.setting.workflow,
        review.source.is_some(),
    )
    .await?
    {
        MergeQueueWorkflow::Supported(workflow) => workflow,
        MergeQueueWorkflow::Missing => {
            return finish(
                state,
                entry,
                QueueTerminal::Failed,
                "configured validation workflow is missing from the target branch",
            )
            .await;
        }
        MergeQueueWorkflow::Invalid(message) => {
            return finish(state, entry, QueueTerminal::Failed, message).await;
        }
    };
    for (job, missing) in [
        (
            &review.setting.dependency_scan_job,
            "required dependency scan job was not found in the target workflow",
        ),
        (
            &review.setting.sast_scan_job,
            "required SAST scan job was not found in the target workflow",
        ),
    ] {
        if !job.is_empty() && !workflow.names.contains(job) {
            return finish(state, entry, QueueTerminal::Failed, missing).await;
        }
    }
    let mode = state.store.repo_secret_protection(review.repo.id).await?;
    let message = format!("Merge PR #{}: {}\n", review.pr.number, review.pr.title);
    if mode == SecretProtectionMode::Block {
        if let Err(response) = require_clean_scan(
            state,
            review.repo.id,
            &review.actor.username,
            mode,
            scan_commit_message(&message),
        )
        .await
        {
            return handle_policy(state, entry, response).await;
        }
    }
    let reusable = entry.base_sha == review.base
        && entry.workflow == review.setting.workflow
        && !entry.candidate_sha.is_empty()
        && review
            .git
            .resolve_commit(&entry.candidate_sha)
            .await?
            .as_deref()
            == Some(entry.candidate_sha.as_str());
    let mut staged = if reusable {
        None
    } else {
        match review
            .git
            .prepare_merge_queue_candidate(QueueCandidateRequest {
                before: review.base,
                head: &entry.head_sha,
                author_name: &review.actor.username,
                author_email: &review.actor.email,
                message: &message,
                at: timestamp(&entry.created_at)?,
                drivers: state
                    .receive
                    .as_ref()
                    .context("merge queue requires the Git receive service")?
                    .merge_drivers(),
            })
            .await
        {
            Ok(candidate) => Some(candidate),
            Err(error) => return handle_git(state, entry, error).await,
        }
    };
    let result = staged
        .as_ref()
        .map_or(entry.candidate_sha.as_str(), |candidate| candidate.oid())
        .to_owned();
    let inspection = staged
        .as_ref()
        .map_or(review.git, |candidate| candidate.repository());
    let rules = match review_requirements(state, review, inspection, &result).await {
        Ok(rules) => rules,
        Err(error) => return handle_store(state, entry, error).await,
    };
    if let Err(response) = scan_candidate(
        state,
        review,
        mode,
        &result,
        staged.as_ref().map(|candidate| candidate.quarantine()),
    )
    .await
    {
        return handle_policy(state, entry, response).await;
    }
    let storage = match check_storage(state, review.repo.id, review.git.as_ref()).await {
        Ok(storage) => storage,
        Err(response) => return handle_policy(state, entry, response).await,
    };
    let outcome = async {
        let reservation = match state
            .store
            .reserve_merge_queue_candidate(
                review.repo,
                review.actor,
                entry,
                review.candidate(rules.as_ref()),
                QueueValidationPlan {
                    base: review.base,
                    candidate: &result,
                    setting: review.setting,
                    jobs: &workflow.jobs,
                    secret_mode: mode,
                    storage,
                    source: review.source.map(|fork| &fork.catalog),
                },
            )
            .await
        {
            Ok(reservation) => reservation,
            Err(error) => return handle_store(state, entry, error).await,
        };
        if let Some(candidate) = &mut staged {
            candidate.promote().await?;
        }
        review
            .git
            .pin_merge_queue_candidate(entry.id, &result)
            .await?;
        reservation.finish().await
    }
    .await;
    drop(staged);
    reconcile_candidate_storage(state, review.repo.id, review.git.as_ref(), storage).await;
    outcome
}
