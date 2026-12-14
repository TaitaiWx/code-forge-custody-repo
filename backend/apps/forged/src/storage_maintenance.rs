mod artifacts;
mod logs;
mod trash;

use std::{io, path::PathBuf, time::Duration};

use anyhow::{Context, Result, ensure};
use forged_objectstore::S3;
use forged_store::Store;
use jiff::{SignedDuration, Timestamp};
use tokio::time::{MissedTickBehavior, interval};
use tokio_util::sync::CancellationToken;

use crate::Config;
use crate::system_observability::logs::{self as event_log, Level};

pub(crate) struct StorageMaintenance {
    registry: PathBuf,
    repositories: PathBuf,
    artifacts: PathBuf,
    backups: PathBuf,
    backup_targets: Vec<String>,
    s3: Option<S3>,
    trash_retention: i64,
    log_retention: i64,
    artifact_retention: i64,
}

impl StorageMaintenance {
    pub(crate) fn new(config: &Config, repositories: PathBuf, s3: Option<S3>) -> Self {
        Self {
            registry: config.data_dir.join("registry"),
            repositories,
            artifacts: config.artifacts_dir(),
            backups: config.backups_dir(),
            backup_targets: config.backup_targets.clone(),
            s3,
            trash_retention: config.trash_retain_days,
            log_retention: config.log_retain_days,
            artifact_retention: config.artifact_retain_days,
        }
    }

    pub(crate) async fn run(self, store: Store, stop: CancellationToken) {
        let mut tick = interval(Duration::from_secs(3600));
        tick.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tick.tick() => (),
            }
            if let Err(error) = self.maintain(&store, &stop).await
                && !stop.is_cancelled()
            {
                eprintln!("storage maintenance failed: {error:#}");
                event_log::record(Level::Error, "Storage maintenance failed", format_args!(""));
            }
        }
    }

    async fn maintain(&self, store: &Store, stop: &CancellationToken) -> Result<()> {
        match tokio::fs::metadata(&self.registry).await {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Ok(metadata) => ensure!(metadata.is_dir(), "invalid registry storage root"),
            Err(error) => return Err(error).context("inspect registry storage root"),
        }
        // Acquire the shared storage maintenance lock before running registry jobs.
        let Some(_lock) = crate::http::try_storage_maintenance_lock(&self.registry).await? else {
            return Ok(());
        };
        if let Err(error) = crate::http::maintain_registry(store, &self.registry, stop).await
            && !stop.is_cancelled()
        {
            eprintln!("registry maintenance failed: {error:#}");
            event_log::record(
                Level::Error,
                "Registry maintenance failed",
                format_args!(""),
            );
        }
        if stop.is_cancelled() {
            return Ok(());
        }
        if let Err(error) = logs::prune_if_due(store, self.log_retention, stop).await
            && !stop.is_cancelled()
        {
            eprintln!("CI log retention failed: {error:#}");
            event_log::record(Level::Error, "CI log retention failed", format_args!(""));
        }
        if stop.is_cancelled() {
            return Ok(());
        }
        if let Err(error) = artifacts::maintain(
            store,
            &self.artifacts,
            self.s3.as_ref(),
            self.artifact_retention,
            stop,
        )
        .await
            && !stop.is_cancelled()
        {
            eprintln!("CI artifact and scan report retention failed: {error:#}");
            event_log::record(
                Level::Error,
                "CI artifact and report retention failed",
                format_args!(""),
            );
        }
        if stop.is_cancelled() {
            return Ok(());
        }
        if let Err(error) =
            trash::purge_if_due(store, &self.repositories, self.trash_retention, stop).await
            && !stop.is_cancelled()
        {
            eprintln!("trash purge failed: {error:#}");
            event_log::record(Level::Error, "Trash purge failed", format_args!(""));
        }
        if stop.is_cancelled() {
            return Ok(());
        }
        if let Err(error) = crate::repository_storage::refresh_sizes_if_due(
            store,
            &self.repositories,
            Timestamp::now(),
            stop,
        )
        .await
            && !stop.is_cancelled()
        {
            eprintln!("repository size refresh failed: {error:#}");
            event_log::record(
                Level::Error,
                "Repository size refresh failed",
                format_args!(""),
            );
        }
        crate::backup::mirror::maintain(store, &self.backups, &self.backup_targets, stop).await
    }
}

fn retention_cutoff(now: Timestamp, days: i64) -> Option<Timestamp> {
    let days = if days > 0 { days } else { 30 };
    let retention = days.checked_mul(86400).map(SignedDuration::from_secs)?;
    now.checked_sub(retention).ok()
}
