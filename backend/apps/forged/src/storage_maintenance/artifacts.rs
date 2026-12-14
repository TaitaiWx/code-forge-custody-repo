use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use forged_objectstore::S3;
use forged_store::{
    ArtifactDeletion, ArtifactDeletionState, ExpiringScanReport, StorageMaintenanceJob, Store,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use tokio_util::sync::CancellationToken;

const SWEEP_TIME: Duration = Duration::from_secs(90);
const DELETE_TIME: Duration = Duration::from_secs(15);
const RETRY: SignedDuration = SignedDuration::from_hours(1);

pub(super) async fn maintain(
    store: &Store,
    root: &Path,
    s3: Option<&S3>,
    days: i64,
    stop: &CancellationToken,
) -> Result<()> {
    let result = retire_if_due(store, days, stop).await;
    if !stop.is_cancelled() {
        let sweep = tokio::time::timeout(SWEEP_TIME, sweep_deletions(store, root, s3, stop));
        match sweep.await {
            Ok(Ok(())) => {}
            Ok(Err(error)) => eprintln!("CI artifact deletion queue failed: {error:#}"),
            Err(_) => eprintln!("CI artifact deletion queue reached its time limit"),
        }
    }
    result
}

async fn retire_if_due(store: &Store, days: i64, stop: &CancellationToken) -> Result<()> {
    let now = Timestamp::now();
    let kind = StorageMaintenanceJob::CiArtifactRetention;
    let Some(cutoff) = super::retention_cutoff(now, days) else {
        return Ok(());
    };
    if !store
        .storage_maintenance_due(kind, now - SignedDuration::from_hours(24))
        .await?
    {
        return Ok(());
    }
    let job = store.start_storage_maintenance(kind).await?;
    let mut progress = Progress::default();
    let result = progress.retire(store, cutoff, stop).await;
    let reports = progress.dependency_reports + progress.sast_reports;
    let mut notes = format!(
        "retired {} artifacts, {} dependency reports and {} SAST reports; {} artifact records could not be retired",
        progress.artifacts, progress.dependency_reports, progress.sast_reports, progress.failures,
    );
    if let Err(error) = &result {
        notes.push_str(&format!("; retention interrupted: {error}"));
    }
    store
        .finish_storage_maintenance(
            kind,
            job,
            result.is_ok() && progress.failures == 0,
            progress.seen + reports,
            progress.artifacts + reports,
            &notes,
        )
        .await?;
    result
}

#[derive(Default)]
struct Progress {
    seen: i64,
    artifacts: i64,
    dependency_reports: i64,
    sast_reports: i64,
    failures: i64,
}

impl Progress {
    async fn retire(
        &mut self,
        store: &Store,
        cutoff: Timestamp,
        stop: &CancellationToken,
    ) -> Result<()> {
        let mut after = 0;
        loop {
            running(stop)?;
            let ids = store.expired_ci_artifacts(cutoff, after).await?;
            if ids.is_empty() {
                break;
            }
            for id in ids {
                running(stop)?;
                after = id;
                self.seen += 1;
                match store.retire_expired_ci_artifact(id, cutoff).await {
                    Ok(true) => self.artifacts += 1,
                    Ok(false) => {}
                    Err(error) => {
                        self.failures += 1;
                        if self.failures == 1 {
                            eprintln!("CI artifact {id} could not be retired: {error:#}");
                        }
                    }
                }
            }
        }
        prune_reports(
            store,
            ExpiringScanReport::Dependency,
            cutoff,
            stop,
            &mut self.dependency_reports,
        )
        .await?;
        prune_reports(
            store,
            ExpiringScanReport::Sast,
            cutoff,
            stop,
            &mut self.sast_reports,
        )
        .await
    }
}

async fn prune_reports(
    store: &Store,
    kind: ExpiringScanReport,
    cutoff: Timestamp,
    stop: &CancellationToken,
    count: &mut i64,
) -> Result<()> {
    let mut after = 0;
    loop {
        running(stop)?;
        let (removed, next) = store.prune_scan_report_batch(kind, cutoff, after).await?;
        *count += removed;
        let Some(id) = next else {
            return Ok(());
        };
        after = id;
    }
}

async fn sweep_deletions(
    store: &Store,
    root: &Path,
    s3: Option<&S3>,
    stop: &CancellationToken,
) -> Result<()> {
    while !stop.is_cancelled() {
        let entries = store.due_ci_artifact_deletions(Timestamp::now()).await?;
        if entries.is_empty() {
            break;
        }
        let batch = stream::iter(entries.into_iter().map(|entry| async move {
            let state = store.ci_artifact_deletion_state(&entry).await;
            let retry = match state {
                Ok(ArtifactDeletionState::Referenced) => {
                    Some(Timestamp::now() + SignedDuration::from_hours(24))
                }
                Ok(ArtifactDeletionState::PendingUpload) => Some(Timestamp::now() + RETRY),
                Ok(ArtifactDeletionState::Unreferenced) => {
                    match tokio::time::timeout(DELETE_TIME, delete_object(root, s3, &entry)).await {
                        Ok(Ok(())) => None,
                        Ok(Err(error)) => {
                            eprintln!("CI artifact {} object deletion failed: {error:#}", entry.id);
                            Some(Timestamp::now() + RETRY)
                        }
                        Err(_) => {
                            eprintln!("CI artifact {} object deletion timed out", entry.id);
                            Some(Timestamp::now() + RETRY)
                        }
                    }
                }
                Err(error) => {
                    eprintln!(
                        "could not check CI artifact {} references: {error:#}",
                        entry.id
                    );
                    Some(Timestamp::now() + RETRY)
                }
            };
            store.finish_ci_artifact_deletion(&entry, retry).await
        }));
        let _: Vec<()> = batch.buffer_unordered(8).try_collect().await?;
    }
    Ok(())
}

async fn delete_object(root: &Path, s3: Option<&S3>, entry: &ArtifactDeletion) -> Result<()> {
    let (remote, key) = entry.object().context("invalid CI artifact location")?;
    if remote {
        s3.context("S3 is not configured")?.delete(key).await
    } else {
        let volume = tokio::fs::metadata(root)
            .await
            .context("inspect CI artifact volume")?;
        ensure!(volume.is_dir(), "CI artifact volume is not a directory");
        crate::object_storage::remove_local(root, key)
            .await
            .context("remove local CI artifact")
    }
}

fn running(stop: &CancellationToken) -> Result<()> {
    ensure!(!stop.is_cancelled(), "CI artifact retention stopped");
    Ok(())
}
