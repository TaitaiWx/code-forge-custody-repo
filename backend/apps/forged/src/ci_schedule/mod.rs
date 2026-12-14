mod cron;

use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;
use forged_store::{Repository, ScheduleCheckpoint, ScheduledPipeline, Store};
use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use tokio::time::{self, Instant, MissedTickBehavior};
use tokio_util::sync::CancellationToken;

use crate::{
    push_ci::{ScheduledWorkflow, scheduled_workflow_files},
    repository_storage,
};

const STARTUP_DELAY: Duration = Duration::from_secs(5);
const TICK: Duration = Duration::from_secs(60);
const MINUTE: SignedDuration = SignedDuration::from_mins(1);
const MAX_LOOKBACK: SignedDuration = SignedDuration::from_hours(24);

pub(crate) async fn run(root: PathBuf, store: Store, shutdown: CancellationToken) {
    let start = Instant::now();
    let mut ticker = time::interval_at(start + TICK, TICK);
    ticker.set_missed_tick_behavior(MissedTickBehavior::Skip);
    tokio::select! {
        _ = shutdown.cancelled() => return,
        _ = time::sleep_until(start + STARTUP_DELAY) => {},
    }

    loop {
        let result = tokio::select! {
            _ = shutdown.cancelled() => return,
            result = scan(&store, &root) => result,
        };
        if let Err(error) = result {
            eprintln!("CI scheduler: {error:#}");
        }
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = ticker.tick() => {},
        }
    }
}

async fn scan(store: &Store, root: &Path) -> Result<()> {
    let now = Timestamp::now().as_second();
    let minute = Timestamp::from_second(now.div_euclid(60) * 60)
        .context("determine current CI schedule minute")?;
    let mut after = 0;
    loop {
        let page = store.ci_schedulable_repository_ids(after).await?;
        let Some(&last) = page.last() else {
            return Ok(());
        };
        for id in page {
            if let Err(error) = scan_repository(store, root, id, minute).await {
                eprintln!("CI scheduler for repository {id}: {error:#}");
            }
        }
        after = last;
    }
}

async fn scan_repository(store: &Store, root: &Path, id: i64, minute: Timestamp) -> Result<()> {
    let Some((repository, git)) = repository_storage::open_repository(store, root, id).await?
    else {
        return Ok(());
    };
    if repository.is_archived {
        return Ok(());
    }
    let reference = format!("refs/heads/{}", repository.default_branch);
    let Some(head) = git.direct_ref_object_id(&reference).await? else {
        return Ok(());
    };
    if git.resolve_commit(&head).await?.as_deref() != Some(head.as_str()) {
        return Ok(());
    }

    // Use the same commit for discovery, history, and enqueue even if the
    // branch tip advances. The store checks the configured branch at commit.
    for source in scheduled_workflow_files(&git, &head).await? {
        let path = source.path();
        let result = async {
            if let Some(workflow) = source.plan(&git).await? {
                evaluate_workflow(store, &repository, &git, &head, path, workflow, minute).await?;
            }
            Ok::<(), anyhow::Error>(())
        }
        .await;
        if let Err(error) = result {
            eprintln!("CI scheduler for repository {id}, workflow {path:?}: {error:#}");
        }
    }
    Ok(())
}

async fn evaluate_workflow(
    store: &Store,
    repository: &Repository,
    git: &ReadRepository,
    head: &str,
    path: &str,
    workflow: ScheduledWorkflow,
    minute: Timestamp,
) -> Result<()> {
    let mut first = minute;
    let configuration = if workflow.catch_up {
        let revision = workflow_revision(git, head, path).await?;
        let configuration = hex::encode(
            Sha256::new()
                .chain_update(&repository.namespace)
                .chain_update(b"\0")
                .chain_update(&repository.default_branch)
                .chain_update(b"\0")
                .chain_update(&revision)
                .finalize(),
        );
        let baseline = store
            .schedule_checkpoint(repository.id, path, &configuration)
            .await?;
        if let Some(checked) = baseline {
            if checked >= minute {
                return Ok(());
            }
            first = (checked + MINUTE).max(minute - MAX_LOOKBACK);
        } else {
            // A new definition starts this minute. Remember the previous
            // minute so a failed enqueue can be retried on the next tick.
            store
                .commit_schedule(
                    repository,
                    path,
                    Some(ScheduleCheckpoint {
                        configuration: &configuration,
                        checked_through: minute - MINUTE,
                    }),
                    None,
                )
                .await?;
        }
        Some(configuration)
    } else {
        None
    };

    let due = cron::latest(&workflow.cron, first, minute);
    let pipeline = due.map(|due| ScheduledPipeline {
        commit: head,
        minute: due,
        plan: &workflow.plan,
    });
    let checkpoint = configuration
        .as_deref()
        .map(|configuration| ScheduleCheckpoint {
            configuration,
            checked_through: minute,
        });
    if pipeline.is_none() && checkpoint.is_none() {
        return Ok(());
    }
    let pipeline_id = store
        .commit_schedule(repository, path, checkpoint, pipeline)
        .await?;
    if let (Some(id), Some(due)) = (pipeline_id, due) {
        eprintln!(
            "CI scheduled pipeline {id} for repository {}, workflow {path:?}, due {due}, caught up: {}",
            repository.id,
            due < minute
        );
    }
    Ok(())
}

async fn workflow_revision(git: &ReadRepository, head: &str, path: &str) -> Result<String> {
    let (status, bytes) = git
        .read_output(&[
            "--literal-pathspecs",
            "log",
            "--first-parent",
            "-1",
            "--format=%H",
            "--no-show-signature",
            head,
            "--",
            path,
        ])
        .await?;
    ensure!(
        status.success(),
        "read scheduled workflow revision: {status}"
    );
    let revision = std::str::from_utf8(&bytes)?.trim();
    ensure!(
        revision.len() == head.len() && revision.bytes().all(|byte| byte.is_ascii_hexdigit()),
        "invalid scheduled workflow revision"
    );
    Ok(revision.to_owned())
}
