use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use forged_store::{RunnerDispatchCandidate, RunnerRouting, Store};
use tokio_util::sync::CancellationToken;

use crate::{
    push_ci, repository_storage,
    system_observability::logs::{self, Level},
};

const DISPATCH_POLL: Duration = Duration::from_millis(500);
const DISPATCH_TIMEOUT: Duration = Duration::from_secs(15);

pub(crate) async fn run(
    repository_root: PathBuf,
    store: Store,
    routing: RunnerRouting,
    shutdown: CancellationToken,
) {
    let mut cursor = None;
    loop {
        let result = tokio::select! {
            _ = shutdown.cancelled() => return,
            result = store.runner_dispatch_candidates(cursor.as_ref(), routing) => result,
        };
        match result {
            Ok(candidates) if !candidates.is_empty() => {
                cursor = None;
                for candidate in candidates {
                    let task = dispatch(&store, &repository_root, &candidate, routing);
                    let result = tokio::select! {
                        _ = shutdown.cancelled() => return,
                        result = tokio::time::timeout(DISPATCH_TIMEOUT, task) => {
                            result.context("Runner dispatch timed out").and_then(|result| result)
                        },
                    };
                    match result {
                        // Re-read workspace order after a pipeline changes.
                        Ok(true) => {
                            cursor = None;
                            break;
                        }
                        Ok(false) => {}
                        Err(error) => {
                            eprintln!("Runner dispatch for pipeline {}: {error:#}", candidate.id);
                            logs::record(
                                Level::Warn,
                                "CI pipeline dispatch failed",
                                format_args!("pipeline={}", candidate.id),
                            );
                        }
                    }
                    cursor = Some(candidate);
                }
                continue;
            }
            Ok(_) => {}
            Err(error) => {
                eprintln!("Runner scheduler: {error:#}");
                logs::record(
                    Level::Error,
                    "Runner scheduler could not load jobs",
                    format_args!(""),
                );
            }
        }
        cursor = None;
        tokio::select! {
            _ = shutdown.cancelled() => return,
            _ = tokio::time::sleep(DISPATCH_POLL) => {}
        }
    }
}

async fn dispatch(
    store: &Store,
    root: &Path,
    candidate: &RunnerDispatchCandidate,
    routing: RunnerRouting,
) -> Result<bool> {
    let Some((_, repo)) =
        repository_storage::open_repository(store, root, candidate.repo_id).await?
    else {
        return Ok(false);
    };
    let stored = store.runner_pipeline_jobs(candidate.id).await?;
    if stored.is_empty() {
        return store
            .fail_unplanned_runner_pipeline(candidate, "The persisted pipeline has no jobs.")
            .await;
    }
    let Some(plan) = push_ci::plan_runner_pipeline(&repo, candidate, routing, stored).await? else {
        return store
            .fail_unplanned_runner_pipeline(
                candidate,
                "The persisted jobs could not be validated against the recorded workflow commit.",
            )
            .await;
    };
    store.advance_runner_pipeline(candidate, &plan).await
}
