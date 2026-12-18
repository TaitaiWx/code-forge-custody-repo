use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use forged_store::{RunnerDispatchCandidate, RunnerPipelinePlan, RunnerRouting, Store};
use futures_util::{StreamExt, stream};
use tokio::time::{Instant, timeout_at};
use tokio_util::sync::CancellationToken;

use crate::{
    push_ci, repository_storage,
    system_observability::logs::{self, Level},
};

const DISPATCH_BATCH: usize = 4;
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
                let batch =
                    cursor.is_none() && RunnerDispatchCandidate::single_workspace_page(&candidates);
                cursor = tokio::select! {
                    _ = shutdown.cancelled() => return,
                    next = dispatch_page(&store, &repository_root, candidates, routing, batch) => next,
                };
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
            _ = store.wait_for_runner_dispatch() => {},
            _ = tokio::time::sleep(DISPATCH_POLL) => {}
        }
    }
}

async fn dispatch_page(
    store: &Store,
    root: &Path,
    mut candidates: Vec<RunnerDispatchCandidate>,
    routing: RunnerRouting,
    batch: bool,
) -> Option<RunnerDispatchCandidate> {
    candidates.truncate(DISPATCH_BATCH);
    if !batch {
        if let Some(index) = candidates
            .windows(2)
            .position(|pair| pair[0].same_workspace(&pair[1]))
        {
            candidates.truncate(index + 1);
        }
        let advanced =
            futures_util::future::join_all(candidates.iter_mut().map(|candidate| async {
                let deadline = Instant::now() + DISPATCH_TIMEOUT;
                let plan = prepare(store, root, candidate, routing, deadline).await;
                publish(store, candidate, plan, deadline).await
            }))
            .await;
        return if advanced.contains(&true) {
            None
        } else {
            candidates.pop()
        };
    }
    let mut plans = stream::iter(candidates)
        .map(|candidate| async move {
            let deadline = Instant::now() + DISPATCH_TIMEOUT;
            let plan = prepare(store, root, &candidate, routing, deadline).await;
            (candidate, plan, deadline)
        })
        .buffered(DISPATCH_BATCH);
    let mut previous = None;
    let mut cursor = None;
    let mut ready = plans.next().await;
    while let Some((mut candidate, plan, deadline)) = ready {
        if let Some(last) = &previous
            && !candidate.follow(last)
        {
            break;
        }
        let (advanced, next) =
            tokio::join!(publish(store, &mut candidate, plan, deadline), plans.next());
        ready = next;
        if advanced {
            previous = Some(candidate);
        } else if previous.is_some() {
            break;
        } else {
            cursor = Some(candidate);
        }
    }
    if previous.is_some() { None } else { cursor }
}

struct Prepared {
    _repository: forged_git::ReadRepository,
    plan: Option<RunnerPipelinePlan>,
}

async fn prepare(
    store: &Store,
    root: &Path,
    candidate: &RunnerDispatchCandidate,
    routing: RunnerRouting,
    deadline: Instant,
) -> Result<Option<Prepared>> {
    timeout_at(deadline, async {
        let Some((_, repo)) =
            repository_storage::open_repository(store, root, candidate.repo_id).await?
        else {
            return Ok(None);
        };
        let plan = push_ci::plan_runner_pipeline(&repo, candidate, routing).await?;
        Ok(Some(Prepared {
            _repository: repo,
            plan,
        }))
    })
    .await
    .context("Runner planning timed out")?
}

async fn publish(
    store: &Store,
    candidate: &mut RunnerDispatchCandidate,
    prepared: Result<Option<Prepared>>,
    deadline: Instant,
) -> bool {
    let result = timeout_at(deadline, async {
        let Some(prepared) = prepared? else {
            return Ok(false);
        };
        match prepared.plan {
            Some(plan) => store.advance_runner_pipeline(candidate, &plan).await,
            None => store.fail_unplanned_runner_pipeline(
                candidate,
                "The persisted jobs could not be validated against the recorded workflow commit.",
            ).await,
        }
    })
    .await
    .context("Runner dispatch timed out")
    .and_then(|result| result);
    result.unwrap_or_else(|error| {
        eprintln!("Runner dispatch for pipeline {}: {error:#}", candidate.id);
        logs::record(
            Level::Warn,
            "CI pipeline dispatch failed",
            format_args!("pipeline={}", candidate.id),
        );
        false
    })
}
