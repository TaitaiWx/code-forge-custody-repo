use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use forged_backup::{SnapshotDatabase, create_scheduled_archive};
use forged_store::copy_sqlite_for_backup;
use jiff::Timestamp;
use tempfile::TempDir;
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::{
    catalog::{BackupDirectory, BackupFile, inspect_backup, latest_archive},
    lock_repository_snapshot,
};
use crate::Config;
use crate::system_observability::logs::{self, Level};

const CONTENDED_WAIT: Duration = Duration::from_secs(2);
const ERROR_WAIT: Duration = Duration::from_secs(300);
const MAX_IDLE_WAIT: Duration = Duration::from_secs(3600);

#[derive(Clone)]
enum Database {
    Sqlite(PathBuf),
    Postgres(Option<Zeroizing<String>>),
}

pub(crate) struct Scheduler {
    snapshot: Snapshotter,
    interval: Duration,
    retain: usize,
}

pub(crate) struct Snapshotter {
    data_dir: PathBuf,
    backups: PathBuf,
    database: Database,
    passphrase: Zeroizing<Vec<u8>>,
}

struct PendingSnapshot {
    workspace: TempDir,
    volume: BackupDirectory,
    output: PathBuf,
    name: String,
}

enum Schedule {
    Wait(Duration),
    Create(BackupDirectory),
}

impl Scheduler {
    pub(crate) fn configure(config: &Config) -> Result<Option<Self>> {
        if config.backup_schedule_hours <= 0 {
            return Ok(None);
        }
        Ok(Some(Self {
            snapshot: Snapshotter::configure(config)?,
            interval: Duration::from_secs(
                (config.backup_schedule_hours as u64).saturating_mul(3600),
            ),
            retain: usize::try_from(config.backup_retain_count).unwrap_or(usize::MAX),
        }))
    }

    pub(crate) async fn run(self, stop: CancellationToken) {
        let mut delay = Duration::ZERO;
        loop {
            tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                _ = tokio::time::sleep(delay) => (),
            }
            delay = match self.create_if_due(&stop).await {
                Ok(next) => next.min(MAX_IDLE_WAIT),
                Err(error) => {
                    if !stop.is_cancelled() {
                        eprintln!("scheduled backup failed: {error:#}");
                        logs::record(Level::Error, "Scheduled backup failed", format_args!(""));
                    }
                    ERROR_WAIT.min(self.interval)
                }
            };
        }
    }

    async fn create_if_due(&self, stop: &CancellationToken) -> Result<Duration> {
        let path = self.snapshot.backups.clone();
        let interval = self.interval;
        let schedule = tokio::task::spawn_blocking(move || check_schedule(&path, interval))
            .await
            .context("join preparation of scheduled backup")??;
        let volume = match schedule {
            Schedule::Wait(delay) => return Ok(delay),
            Schedule::Create(volume) => volume,
        };
        let backup = self
            .snapshot
            .create(volume, Some(self.retain), stop.clone())
            .await?;
        eprintln!("scheduled backup created at {}", backup.path.display());
        logs::record(
            Level::Info,
            "Scheduled backup created",
            format_args!("file={} bytes={}", backup.name, backup.bytes),
        );
        Ok(self.interval)
    }
}

impl Snapshotter {
    pub(crate) fn configure(config: &Config) -> Result<Self> {
        let database = if config.uses_postgres() {
            let dsn = config
                .backup_postgres_dump
                .then(|| config.postgres_dsn().map(Zeroizing::new))
                .transpose()?;
            Database::Postgres(dsn)
        } else {
            Database::Sqlite(config.db_path())
        };
        Ok(Self {
            data_dir: config.data_dir.clone(),
            backups: config.backups_dir(),
            database,
            passphrase: Zeroizing::new(config.backup_passphrase.as_bytes().to_vec()),
        })
    }

    pub(crate) async fn create(
        &self,
        volume: BackupDirectory,
        retain: Option<usize>,
        stop: CancellationToken,
    ) -> Result<BackupFile> {
        anyhow::ensure!(!stop.is_cancelled(), "backup stopped");
        let encrypted = !self.passphrase.is_empty();
        let repositories = self.data_dir.join("repos");
        let (pending, layout) = tokio::task::spawn_blocking(move || {
            let layout = lock_repository_snapshot(&repositories)?;
            let pending = prepare_snapshot(volume, encrypted)?;
            Ok::<_, anyhow::Error>((pending, layout))
        })
        .await
        .context("join preparation of backup archive")??;
        let sqlite = pending.workspace.path().join("database.sqlite");
        if let Database::Sqlite(source) = &self.database {
            copy_sqlite_for_backup(source, &sqlite).await?;
        }
        anyhow::ensure!(!stop.is_cancelled(), "backup stopped");

        let data_dir = self.data_dir.clone();
        let database = self.database.clone();
        let passphrase = self.passphrase.clone();
        tokio::task::spawn_blocking(move || {
            let _layout = layout;
            let database = match &database {
                Database::Sqlite(_) => SnapshotDatabase::Sqlite(&sqlite),
                Database::Postgres(dsn) => {
                    SnapshotDatabase::Postgres(dsn.as_ref().map(|dsn| dsn.as_str()))
                }
            };
            create_scheduled_archive(
                &data_dir,
                &pending.output,
                pending.workspace.path(),
                database,
                &passphrase,
                || stop.is_cancelled(),
            )?;
            if let Some(retain) = retain
                && let Err(error) = pending.volume.prune(retain)
            {
                eprintln!("could not prune old scheduled backups: {error:#}");
            }
            inspect_backup(&pending.volume.root, &pending.name)?
                .context("published backup archive is unavailable")
        })
        .await
        .context("join backup archive publication")?
    }
}

fn check_schedule(path: &Path, interval: Duration) -> Result<Schedule> {
    let Some(volume) = BackupDirectory::try_write(path)? else {
        return Ok(Schedule::Wait(CONTENDED_WAIT.min(interval)));
    };
    if let Some(file) = latest_archive(&volume.root)? {
        let elapsed = file.modified.elapsed().unwrap_or_default();
        if let Some(wait) = interval.checked_sub(elapsed).filter(|wait| !wait.is_zero()) {
            volume.clear_abandoned_work()?;
            return Ok(Schedule::Wait(wait));
        }
    }
    Ok(Schedule::Create(volume))
}

fn prepare_snapshot(volume: BackupDirectory, encrypted: bool) -> Result<PendingSnapshot> {
    volume.clear_abandoned_work()?;
    let workspace = volume.work()?;
    let timestamp = Timestamp::now().strftime("%Y%m%d-%H%M%S%.9f");
    let extension = if encrypted { "tar.gz.enc" } else { "tar.gz" };
    let name = format!("forged-{timestamp}.{extension}");
    let output = volume.root.join(&name);
    Ok(PendingSnapshot {
        workspace,
        volume,
        output,
        name,
    })
}
