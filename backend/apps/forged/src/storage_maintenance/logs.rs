use anyhow::{Result, ensure};
use forged_store::{StorageMaintenanceJob, Store};
use jiff::{SignedDuration, Timestamp};
use tokio_util::sync::CancellationToken;

pub(super) async fn prune_if_due(
    store: &Store,
    retention_days: i64,
    stop: &CancellationToken,
) -> Result<()> {
    let now = Timestamp::now();
    let kind = StorageMaintenanceJob::CiLogRetention;
    let Some(cutoff) = super::retention_cutoff(now, retention_days) else {
        return Ok(());
    };
    if !store
        .storage_maintenance_due(kind, now - SignedDuration::from_hours(24))
        .await?
    {
        return Ok(());
    }
    let job = store.start_storage_maintenance(kind).await?;
    let mut removed = 0;
    let result = prune(store, cutoff, &mut removed, stop).await;
    let mut notes = format!(
        "pruned {removed} CI log lines older than {}",
        jiff::tz::Offset::UTC.to_datetime(cutoff).date()
    );
    if let Err(error) = &result {
        notes.push_str(&format!("; prune interrupted: {error}"));
    }
    store
        .finish_storage_maintenance(kind, job, result.is_ok(), removed, removed, &notes)
        .await?;
    result
}

async fn prune(
    store: &Store,
    cutoff: Timestamp,
    removed: &mut i64,
    stop: &CancellationToken,
) -> Result<()> {
    let mut cursor = (0, 0);
    loop {
        ensure!(!stop.is_cancelled(), "CI log pruning interrupted");
        let (count, next) = store.prune_job_log_batch(cutoff, cursor).await?;
        *removed += count;
        let Some(next) = next else {
            return Ok(());
        };
        cursor = next;
    }
}
