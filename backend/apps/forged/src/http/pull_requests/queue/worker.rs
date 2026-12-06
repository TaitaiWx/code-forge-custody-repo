use std::{future::Future, io, sync::Arc, time::Duration};

use anyhow::{Context, Result};
use chrono::{DateTime, TimeDelta, Utc};
use forged_git::ReadRepository;
use forged_store::{
    Identity, MergeQueueSetting, MergeQueueWork, PullRequest, QueueMergeCandidate,
    QueueScanDecision, QueueScanInput, QueueTerminal, ReadableRepository, Store,
};
use tokio::time::{MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

use crate::{
    Config,
    git_access::{self, AccessError},
    git_receive::ReceiveSettings,
    repository_storage,
};

use super::{ForkSource, RepositoryState, target_is_advertised_default, verify_source_fork};

mod candidate;
mod policy;
mod publication;

use candidate::start_candidate;
use policy::handle_store;
use publication::publish;

const BATCH_SIZE: i64 = 16;
const TICK: Duration = Duration::from_secs(2);
const CHECK_TIMEOUT: TimeDelta = TimeDelta::hours(2);

struct Advisory {
    source: Option<String>,
    interval: Duration,
}

pub(crate) fn run(
    store: Store,
    config: &Config,
    receive: Arc<ReceiveSettings>,
    advisory_source: Option<String>,
    shutdown: CancellationToken,
) -> impl Future<Output = ()> + Send + 'static {
    let advisory = Advisory {
        source: advisory_source,
        interval: config.osv_rescan_interval,
    };
    let state = RepositoryState::new(
        store,
        config,
        None,
        None,
        Some(receive),
        crate::mail_tasks::MailDelivery::configure(config, false),
    );
    work(state, advisory, shutdown)
}

async fn work(state: RepositoryState, advisory: Advisory, shutdown: CancellationToken) {
    let mut schedule = interval(TICK);
    schedule.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = schedule.tick() => {}
        }
        let entries = match state.store.merge_queue_work(BATCH_SIZE).await {
            Ok(entries) => entries,
            Err(error) => {
                eprintln!("merge queue work: {error:#}");
                continue;
            }
        };
        for entry in entries {
            if shutdown.is_cancelled() {
                return;
            }
            if let Err(error) = process(&state, &advisory, &entry).await {
                eprintln!("merge queue entry {}: {error:#}", entry.id);
            }
        }
    }
}

async fn process(
    state: &RepositoryState,
    advisory: &Advisory,
    scheduled: &MergeQueueWork,
) -> Result<()> {
    let _queue = match forged_git::lock_repository_merge_queue(
        state.repositories(),
        scheduled.repo_id,
        Duration::ZERO,
    )
    .await
    {
        Ok(queue) => queue,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::WouldBlock) =>
        {
            return Ok(());
        }
        Err(error) => return Err(error),
    };
    let Some(entry) = state.store.load_merge_queue_work(scheduled.id).await? else {
        return Ok(());
    };
    state.store.mark_merge_queue_checked(entry.id).await?;
    if entry.cleanup {
        if let Some((_, git)) =
            repository_storage::open_repository(&state.store, state.repositories(), entry.repo_id)
                .await?
        {
            git.drop_merge_queue_candidate(entry.id).await?;
        }
        state.store.clear_merge_queue_cleanup(&entry).await?;
        return Ok(());
    }
    if !matches!(entry.status.as_str(), "queued" | "checking") {
        return Ok(());
    }
    let Some(pr) = state
        .store
        .pull_request(entry.repo_id, entry.pr_number)
        .await?
    else {
        return Ok(());
    };
    if pr.id != entry.pr_id {
        return Ok(());
    }
    if pr.state == "merged" && pr.merge_commit.as_deref() == Some(entry.candidate_sha.as_str()) {
        return finish(state, &entry, QueueTerminal::Merged, "").await;
    }
    let Some(catalog) = state.store.repository_by_id(entry.repo_id).await? else {
        return finish(
            state,
            &entry,
            QueueTerminal::Canceled,
            "repository was deleted",
        )
        .await;
    };
    let Some(actor) = state.store.merge_queue_actor(&entry).await? else {
        return finish(
            state,
            &entry,
            QueueTerminal::Canceled,
            "the user who queued this pull request lost write access",
        )
        .await;
    };
    if catalog.is_archived
        || pr.state != "open"
        || pr.is_draft
        || pr.target_branch != entry.target_branch
    {
        return finish(
            state,
            &entry,
            QueueTerminal::Canceled,
            "pull request or target branch is no longer eligible",
        )
        .await;
    }
    let origin = match git_access::lookup(
        &state.store,
        &catalog.namespace,
        &catalog.name,
        Some(actor.id),
    )
    .await
    {
        Ok(repo) if repo.id == catalog.id => repo,
        Ok(_) | Err(AccessError::Moved | AccessError::NotFound) => return Ok(()),
        Err(AccessError::Forbidden | AccessError::Unauthenticated) => {
            return finish(
                state,
                &entry,
                QueueTerminal::Canceled,
                "the user who queued this pull request lost write access",
            )
            .await;
        }
        Err(AccessError::Unavailable(error)) => return Err(error),
    };
    if !origin.can_write {
        return finish(
            state,
            &entry,
            QueueTerminal::Canceled,
            "the user who queued this pull request lost write access",
        )
        .await;
    }
    let (repo, git) = match git_access::open_authorized(
        &state.store,
        state.repositories(),
        origin,
        Some(actor.id),
    )
    .await
    {
        Ok(opened) => opened,
        Err(AccessError::Unavailable(error)) => return Err(error),
        Err(_) => return Ok(()),
    };
    if !repo.can_write {
        return Ok(());
    }
    let Some(base) = git
        .resolve_stored_branch_commit(&entry.target_branch)
        .await?
    else {
        return finish(
            state,
            &entry,
            QueueTerminal::Failed,
            "target branch no longer exists",
        )
        .await;
    };
    if base == entry.candidate_sha {
        // The Git receipt, rather than the branch tip alone, proves who merged.
        return Ok(());
    }
    let setting = state
        .store
        .merge_queue_setting(repo.id, &entry.target_branch)
        .await?;
    if setting.workflow.is_empty() {
        return finish(
            state,
            &entry,
            QueueTerminal::Canceled,
            "target branch no longer uses the merge queue",
        )
        .await;
    }
    let head = git
        .resolve_pull_request_head(&pr.source_branch, pr.source_repo_id)
        .await?;
    if head.as_deref() != Some(entry.head_sha.as_str()) {
        let cause = if pr.source_repo_id.is_some() {
            "fork branch changed; review and requeue the new head"
        } else {
            "source branch changed; review and requeue the new head"
        };
        let terminal = if pr.source_repo_id.is_some() {
            QueueTerminal::Canceled
        } else {
            QueueTerminal::Failed
        };
        return finish(state, &entry, terminal, cause).await;
    }
    let source = match verify_source_fork(state, &repo, &pr, &entry.head_sha).await {
        Ok(source) => source,
        Err(response) if response.status().is_client_error() => {
            return finish(
                state,
                &entry,
                QueueTerminal::Canceled,
                "fork branch changed; review and requeue the new head",
            )
            .await;
        }
        Err(_) => return Ok(()),
    };
    let approval_root = state.store.push_approval_root(repo.id).await?;
    let _approval = match approval_root {
        Some(id) => Some(
            forged_git::lock_repository_approval_policy(
                state.repositories(),
                id,
                crate::git_access::LOCK_TIMEOUT,
            )
            .await?,
        ),
        None => None,
    };
    let advertised = target_is_advertised_default(&git, &entry.target_branch).await?;
    let review = ReviewContext {
        git: &git,
        repo: &repo,
        actor: &actor,
        pr: &pr,
        entry: &entry,
        setting: &setting,
        base: &base,
        approval_root,
        advertised,
        source: source.as_ref(),
    };
    advance(state, advisory, review).await
}

struct ReviewContext<'a> {
    git: &'a ReadRepository,
    repo: &'a ReadableRepository,
    actor: &'a Identity,
    pr: &'a PullRequest,
    entry: &'a MergeQueueWork,
    setting: &'a MergeQueueSetting,
    base: &'a str,
    approval_root: Option<i64>,
    advertised: bool,
    source: Option<&'a ForkSource>,
}

impl ReviewContext<'_> {
    fn candidate<'a>(
        &'a self,
        codeowners: Option<&'a forged_store::CodeownerRequirements>,
    ) -> QueueMergeCandidate<'a> {
        QueueMergeCandidate {
            request: self.pr,
            head: &self.entry.head_sha,
            advertised_default: self.advertised,
            approval_root: self.approval_root,
            codeowners,
            workflow: &self.setting.workflow,
        }
    }
}

async fn advance(
    state: &RepositoryState,
    advisory: &Advisory,
    review: ReviewContext<'_>,
) -> Result<()> {
    let entry = review.entry;
    if entry.base_sha != review.base
        || entry.workflow != review.setting.workflow
        || entry.candidate_sha.is_empty()
        || entry.pipeline_id.is_none()
    {
        return start_candidate(state, &review).await;
    }
    let pipeline = match state.store.merge_queue_pipeline(entry).await {
        Ok(Some(pipeline)) => pipeline,
        Ok(None) => {
            return finish(
                state,
                entry,
                QueueTerminal::Failed,
                "validation pipeline is missing",
            )
            .await;
        }
        Err(error) => return handle_store(state, entry, error).await,
    };
    let deadline = timestamp(&entry.started_at)? + CHECK_TIMEOUT;
    match pipeline.status.as_str() {
        "success" => {
            let valid_time = pipeline
                .finished_at
                .as_deref()
                .and_then(|finished| timestamp(finished).ok())
                .is_some_and(|finished| finished <= deadline);
            if !valid_time {
                return finish(
                    state,
                    entry,
                    QueueTerminal::Failed,
                    "merge result pipeline timed out",
                )
                .await;
            }
            let pipeline_id = entry.pipeline_id.context("missing validation pipeline")?;
            let gate = state
                .store
                .merge_queue_scan_gates(QueueScanInput {
                    pipeline_id,
                    repo_id: entry.repo_id,
                    candidate_sha: &entry.candidate_sha,
                    base_sha: &entry.base_sha,
                    workflow: &entry.workflow,
                    dependency_job: &review.setting.dependency_scan_job,
                    sast_job: &review.setting.sast_scan_job,
                    advisory_source: advisory.source.as_deref(),
                    now: Utc::now(),
                    deadline,
                    rescan_interval: advisory.interval,
                })
                .await?;
            match gate {
                QueueScanDecision::Ready => publish(state, advisory, &review).await,
                QueueScanDecision::Waiting => Ok(()),
                QueueScanDecision::Blocked(reason) => {
                    finish(state, entry, QueueTerminal::Failed, reason).await
                }
            }
        }
        "failure" | "canceled" => {
            finish(
                state,
                entry,
                QueueTerminal::Failed,
                &format!("merge result pipeline {}", pipeline.status),
            )
            .await
        }
        _ if Utc::now() >= deadline => {
            finish(
                state,
                entry,
                QueueTerminal::Failed,
                "merge result pipeline timed out",
            )
            .await
        }
        _ => Ok(()),
    }
}

async fn finish(
    state: &RepositoryState,
    entry: &MergeQueueWork,
    terminal: QueueTerminal,
    reason: &str,
) -> Result<()> {
    state
        .store
        .finish_merge_queue_work(entry, terminal, reason)
        .await?;
    Ok(())
}

fn timestamp(text: &str) -> Result<DateTime<Utc>> {
    Ok(DateTime::parse_from_rfc3339(text)?.with_timezone(&Utc))
}
