use anyhow::{Context, Result};
use forged_git::PullRequestPublication;
use forged_store::{QueuePublication, QueueTerminal, RecordedMergeEffect};

use crate::http::git_changes::check_storage;

use super::super::super::Summary;
use super::{
    Advisory, RepositoryState, ReviewContext, finish,
    policy::{handle_git, handle_policy, handle_store, review_requirements, scan_candidate},
};

pub(super) async fn publish(
    state: &RepositoryState,
    advisory: &Advisory,
    review: &ReviewContext<'_>,
) -> Result<()> {
    let entry = review.entry;
    let result = &entry.candidate_sha;
    let mode = state.store.repo_secret_protection(review.repo.id).await?;
    let rules = match review_requirements(state, review, review.git, result).await {
        Ok(rules) => rules,
        Err(error) => return handle_store(state, entry, error).await,
    };
    if let Err(response) = scan_candidate(state, review, mode, result, None).await {
        return handle_policy(state, entry, response).await;
    }
    let storage = match check_storage(state, review.repo.id, review.git.as_ref()).await {
        Ok(storage) => storage,
        Err(response) => return handle_policy(state, entry, response).await,
    };
    let reservation = match state
        .store
        .reserve_merge_queue_publication(
            review.repo,
            review.actor,
            entry,
            review.candidate(rules.as_ref()),
            QueuePublication {
                setting: review.setting,
                secret_mode: mode,
                storage,
                advisory_source: advisory.source.as_deref(),
                rescan_interval: advisory.interval,
                source: review.source.map(|fork| &fork.catalog),
            },
        )
        .await
    {
        Ok(Some(reservation)) => reservation,
        Ok(None) => return Ok(()),
        Err(error) => return handle_store(state, entry, error).await,
    };
    let executable = std::env::current_exe().context("find queue Git journal hook")?;
    let payload = serde_json::value::to_raw_value(&Summary::from(review.pr))?;
    let request = PullRequestPublication {
        pr_id: review.pr.id,
        pusher: &review.actor.username,
        target: &entry.target_branch,
        source: &review.pr.source_branch,
        before: review.base,
        head: &entry.head_sha,
        result,
        auto: true,
        payload,
    };
    let applied = if let Some(fork) = review.source {
        review
            .git
            .publish_fork_merge_queue_candidate(&executable, entry.id, request, &fork.git)
            .await
    } else {
        review
            .git
            .publish_merge_queue_candidate(&executable, entry.id, request)
            .await
    };
    let event = match applied {
        Ok(event) => event,
        Err(error) => {
            drop(reservation);
            return handle_git(state, entry, error).await;
        }
    };
    reservation.finish().await?;
    let catalog = state.store.repository(review.repo.id).await?;
    let merge = event
        .merge
        .context("queued merge receipt omitted its pull request")?;
    state
        .store
        .persist_recorded_merge_effects(
            &catalog,
            RecordedMergeEffect {
                event_id: &event.id,
                pr_id: merge.pr_id,
                commit: result,
                at: event.at,
                auto: merge.auto,
                pusher: &event.pusher,
                queue_entry: merge.queue_entry,
                payload: &merge.payload,
            },
        )
        .await?;
    finish(state, entry, QueueTerminal::Merged, "").await
}
