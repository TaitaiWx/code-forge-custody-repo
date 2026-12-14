mod garbage_collection;
mod scrub;
mod uploads;

use std::{fs::File, path::Path};

use anyhow::{Result, ensure};
use forged_store::{StorageMaintenanceJob, Store};
use jiff::{SignedDuration, Timestamp};
use tokio_util::sync::CancellationToken;

use super::fs;

const PAGE: i64 = 256;
const BLOB_AGE: SignedDuration = SignedDuration::from_hours(24);
const GC_PERIOD: SignedDuration = SignedDuration::from_hours(6);
const SCRUB_PERIOD: SignedDuration = SignedDuration::from_hours(24 * 7);

struct JobProgress {
    seen: i64,
    acted: i64,
    position: String,
    bytes: u64,
}

impl JobProgress {
    fn new() -> Self {
        Self {
            seen: 0,
            acted: 0,
            position: String::new(),
            bytes: 0,
        }
    }
}

pub(crate) async fn try_storage_maintenance_lock(root: &Path) -> Result<Option<File>> {
    fs::try_exclusive_lock(root, fs::MAINTENANCE_LOCK).await
}

pub(crate) async fn maintain_registry(
    store: &Store,
    root: &Path,
    stop: &CancellationToken,
) -> Result<()> {
    let at = Timestamp::now();
    if let Err(error) = uploads::expire(store, root, at - BLOB_AGE, stop).await
        && !stop.is_cancelled()
    {
        eprintln!("registry upload expiry failed: {error:#}");
    }
    running(stop)?;
    let collection = StorageMaintenanceJob::RegistryCollection;
    if store
        .storage_maintenance_due(collection, at - GC_PERIOD)
        .await?
        && let Some(_gc) = fs::try_exclusive_lock(root, fs::BLOB_GC_LOCK).await?
    {
        let job = store.start_storage_maintenance(collection).await?;
        let mut progress = JobProgress::new();
        let result =
            garbage_collection::collect(store, root, at - BLOB_AGE, stop, &mut progress).await;
        let notes = match &result {
            Ok(()) => format!("reclaimed {} unreferenced registry blobs", progress.acted),
            Err(error) => format!("registry collection stopped: {error:#}"),
        };
        record(store, job, result.is_ok(), &progress, &notes, None).await?;
        if let Err(error) = result
            && !stop.is_cancelled()
        {
            eprintln!("registry blob collection failed: {error:#}");
        }
    }
    running(stop)?;
    let scrub = StorageMaintenanceJob::RegistryScrub;
    if store
        .storage_maintenance_due(scrub, at - SCRUB_PERIOD)
        .await?
    {
        let job = store.start_storage_maintenance(scrub).await?;
        let mut progress = JobProgress::new();
        let result = scrub::check(store, root, stop, &mut progress).await;
        let summary = format!(
            "checked {} blobs ({} bytes), {} require attention",
            progress.seen, progress.bytes, progress.acted
        );
        let notes = match &result {
            Ok(()) => summary,
            Err(error) => format!("{summary}; registry scrub stopped: {error:#}"),
        };
        let position = result.is_ok().then_some(progress.position.as_str());
        record(
            store,
            job,
            result.is_ok() && progress.acted == 0,
            &progress,
            &notes,
            position,
        )
        .await?;
        if let Err(error) = result
            && !stop.is_cancelled()
        {
            eprintln!("registry checksum scrub stopped: {error:#}");
        }
    }
    Ok(())
}

async fn record(
    store: &Store,
    job: i64,
    ok: bool,
    progress: &JobProgress,
    notes: &str,
    position: Option<&str>,
) -> Result<()> {
    let notes: String = notes
        .chars()
        .filter(|character| !character.is_control())
        .take(1024)
        .collect();
    store
        .finish_registry_job(job, ok, progress.seen, progress.acted, &notes, position)
        .await
}

fn running(stop: &CancellationToken) -> Result<()> {
    ensure!(!stop.is_cancelled(), "registry maintenance interrupted");
    Ok(())
}
