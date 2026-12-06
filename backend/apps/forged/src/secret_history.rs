use std::{
    collections::HashSet,
    io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Result;
use forged_git::{ReadRepository, SecretFinding, SecretHistoryLock};
use forged_store::{SecretHistoryFinding, SecretHistoryJob, Store};
use futures_util::{StreamExt, stream::FuturesUnordered};
use tokio::time::{MissedTickBehavior, interval, timeout};
use tokio_util::sync::CancellationToken;

const CONCURRENT_JOBS: usize = 2;
const POLL_INTERVAL: Duration = Duration::from_secs(1);
const DATABASE_TIMEOUT: Duration = Duration::from_secs(3);
const LOCATION_TIMEOUT: Duration = Duration::from_secs(1);
const BUSY_DELAY: Duration = Duration::from_secs(2);
const ERROR_DELAY: Duration = Duration::from_secs(30);

pub(crate) async fn run(root: PathBuf, store: Store, shutdown: CancellationToken) {
    let mut poll = interval(POLL_INTERVAL);
    poll.set_missed_tick_behavior(MissedTickBehavior::Skip);
    let mut in_flight = HashSet::new();
    let mut jobs = FuturesUnordered::new();
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            Some((id, result)) = jobs.next(), if !jobs.is_empty() => {
                in_flight.remove(&id);
                if let Err(error) = result {
                    eprintln!("historical secret scan for repository {id} unavailable: {error:#}");
                    if let Ok(Err(error)) = timeout(DATABASE_TIMEOUT, store.delay_secret_history(id, ERROR_DELAY)).await {
                        eprintln!("could not delay historical secret scan for repository {id}: {error:#}");
                    }
                }
            }
            _ = poll.tick(), if jobs.len() < CONCURRENT_JOBS => {
                match timeout(DATABASE_TIMEOUT, store.secret_history_work()).await {
                    Ok(Ok(ids)) => {
                        for id in ids {
                            if in_flight.insert(id) {
                                let root = &root;
                                let store = &store;
                                jobs.push(async move { (id, process(root, store, id).await) });
                            }
                            if jobs.len() == CONCURRENT_JOBS {
                                break;
                            }
                        }
                    }
                    Ok(Err(error)) => eprintln!("could not load historical secret scan work: {error:#}"),
                    Err(_) => eprintln!("timed out listing historical secret scan work"),
                }
            }
        }
    }
    // Dropping the futures cancels Git reads without changing their saved
    // cursor. The Git process wrapper retains the file locks until it exits.
    drop(jobs);
}

async fn process(root: &Path, store: &Store, id: i64) -> Result<()> {
    let Some(scan_lock) = forged_git::try_lock_secret_history(root, id).await? else {
        return store.delay_secret_history(id, BUSY_DELAY).await;
    };
    let location = match forged_git::lock_repository_for_read(root, id, LOCATION_TIMEOUT).await {
        Ok(location) => location,
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::WouldBlock) =>
        {
            return store.delay_secret_history(id, BUSY_DELAY).await;
        }
        Err(error) => return Err(error),
    };
    let Some(job) = store.secret_history_job(id).await? else {
        return Ok(());
    };
    if !job.active() && !job.cleanup_pending {
        return Ok(());
    }
    let Some(metadata) = store.secret_history_repository(id).await? else {
        return Ok(());
    };
    let git = if metadata.deleted || job.cleanup_pending {
        location
            .open_if_present_for_maintenance(&metadata.namespace, &metadata.name)
            .await?
    } else {
        location.open(&metadata.namespace, &metadata.name).await?
    };
    if job.cleanup_pending {
        return clear(store, git.as_ref(), &scan_lock, &job).await;
    }
    if metadata.deleted {
        return finish(
            store,
            git.as_ref(),
            &scan_lock,
            &job,
            "canceled",
            "repository_deleted",
        )
        .await;
    }
    let Some(git) = git.as_ref() else {
        return finish(store, None, &scan_lock, &job, "failed", "unavailable").await;
    };
    if job.status == "queued" {
        let snapshot = match git.prepare_secret_history(&scan_lock, job.generation).await {
            Ok(snapshot) => snapshot,
            Err(error) => {
                eprintln!(
                    "could not prepare historical scan snapshot for repository {id}: {error:#}"
                );
                return finish(store, Some(git), &scan_lock, &job, "failed", "unavailable").await;
            }
        };
        return store
            .start_secret_history(&job, snapshot.total, snapshot.shallow)
            .await;
    }

    let batch = match git
        .scan_secret_history_batch(&scan_lock, job.generation, job.checked_objects)
        .await
    {
        Ok(batch)
            if batch.total == job.total_objects
                && batch.checked >= job.checked_objects
                && (batch.checked > job.checked_objects || batch.checked == batch.total) =>
        {
            batch
        }
        Ok(_) => {
            return finish(store, Some(git), &scan_lock, &job, "failed", "unavailable").await;
        }
        Err(error) => {
            eprintln!("historical scan batch for repository {id} unavailable: {error:#}");
            return finish(store, Some(git), &scan_lock, &job, "failed", "unavailable").await;
        }
    };
    let findings = redacted_findings(batch.findings);
    if store
        .checkpoint_secret_history(&job, batch.checked, batch.skipped, &findings)
        .await?
    {
        clear(store, Some(git), &scan_lock, &job).await?;
    }
    Ok(())
}

async fn finish(
    store: &Store,
    git: Option<&ReadRepository>,
    lock: &SecretHistoryLock,
    job: &SecretHistoryJob,
    status: &str,
    reason: &str,
) -> Result<()> {
    if store.finish_secret_history(job, status, reason).await? {
        clear(store, git, lock, job).await?;
    }
    Ok(())
}

async fn clear(
    store: &Store,
    git: Option<&ReadRepository>,
    lock: &SecretHistoryLock,
    job: &SecretHistoryJob,
) -> Result<()> {
    if let Some(git) = git {
        git.clear_secret_history(lock).await?;
    }
    store.clear_secret_history_cleanup(job).await
}

pub(crate) fn redacted_findings(findings: Vec<SecretFinding>) -> Vec<SecretHistoryFinding> {
    findings
        .into_iter()
        .map(|finding| SecretHistoryFinding {
            object: finding.object,
            rule: finding.rule.to_owned(),
            kind: finding.kind.to_owned(),
            line: i64::try_from(finding.line).unwrap_or(i64::MAX),
        })
        .collect()
}
