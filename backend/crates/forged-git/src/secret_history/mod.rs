mod manifest;
mod objects;

use self::objects::{object_id, read_line};
use crate::{
    ReadRepository, open_git_lock,
    secret_scan::{
        MAX_FINDINGS, MAX_OBJECT_BYTES, MAX_OBJECTS, MAX_SCAN_BYTES, SCAN_TIMEOUT, SecretFinding,
        acquire_scan_slot,
    },
};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

const LOCK_NAMESPACE: &str = ".forged-secret-history";
const HISTORY_REF_PREFIX: &str = "refs/forged/secret-history/";
const BATCH_OBJECTS: usize = 1024;
const BATCH_BYTES: usize = 32 << 20;
const PREPARE_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const BATCH_TIMEOUT: Duration = Duration::from_secs(45);
const CLEANUP_TIMEOUT: Duration = Duration::from_secs(15);

/// Persistent repository lock coordinating secret history scans across workers.
pub struct SecretHistoryLock {
    root: PathBuf,
    id: i64,
    file: Arc<File>,
}

pub async fn try_lock_secret_history(root: &Path, id: i64) -> Result<Option<SecretHistoryLock>> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        let root = root.canonicalize().context("resolve Git storage root")?;
        let file = open_git_lock(&root, LOCK_NAMESPACE, id)?;
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => Ok(Some(SecretHistoryLock {
                root,
                id,
                file: Arc::new(file),
            })),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
            Err(error) => Err(error).context("lock repository secret history"),
        }
    })
    .await?
}

pub struct HistorySnapshot {
    pub total: i64,
    pub shallow: bool,
}

pub struct HistoryBatch {
    pub total: i64,
    pub checked: i64,
    pub skipped: i64,
    pub findings: Vec<SecretFinding>,
}

pub struct HistoryScanResult {
    pub complete: bool,
    pub reason: Option<&'static str>,
    pub findings: Vec<SecretFinding>,
}

#[derive(Debug)]
enum HistoryStop {
    Limit,
    Timeout,
}

impl HistoryStop {
    fn reason(&self) -> &'static str {
        match self {
            Self::Limit => "scan_limit",
            Self::Timeout => "timeout",
        }
    }
}

impl fmt::Display for HistoryStop {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.reason())
    }
}

impl std::error::Error for HistoryStop {}

impl ReadRepository {
    /// Pin the branch and tag tips and persist a resumable scan worklist.
    pub async fn prepare_secret_history(
        &self,
        lock: &SecretHistoryLock,
        generation: i64,
    ) -> Result<HistorySnapshot> {
        self.check_secret_history_lock(lock)?;
        let deadline = Instant::now() + PREPARE_TIMEOUT;
        let path = manifest::path(&self.path, generation);
        if let Some(manifest) = before(deadline, manifest::open(&path)).await? {
            return Ok(manifest.snapshot);
        }
        self.clear_history(deadline, lock).await?;

        let shallow = self.history_is_shallow(deadline, lock).await?;
        let tips = self
            .history_tips(deadline, lock, &["refs/heads/", "refs/tags/"])
            .await?;
        self.update_history_refs(deadline, lock, &tips, true)
            .await?;

        self.write_history_manifest(lock, &path, deadline, &tips, shallow)
            .await
    }

    /// Resume at the last checkpoint and inspect known-size objects only.
    pub async fn scan_secret_history_batch(
        &self,
        lock: &SecretHistoryLock,
        generation: i64,
        checked: i64,
    ) -> Result<HistoryBatch> {
        self.check_secret_history_lock(lock)?;
        let deadline = Instant::now() + BATCH_TIMEOUT;
        let path = manifest::path(&self.path, generation);
        let manifest = before(deadline, manifest::open(&path))
            .await?
            .context("missing Git history scan manifest")?;
        let total = manifest.snapshot.total;
        ensure!(
            (0..=total).contains(&checked),
            "invalid Git history scan checkpoint"
        );
        let mut batch = HistoryBatch {
            total,
            checked,
            skipped: 0,
            findings: Vec::new(),
        };
        let count = (total - checked).min(BATCH_OBJECTS as i64) as usize;
        if count == 0 {
            return Ok(batch);
        }
        let ids = before(deadline, manifest.read_ids(checked, count)).await?;
        let objects = self.history_objects(&lock.file, deadline, &ids).await?;
        let mut bytes = 0;
        let mut selected = Vec::new();
        for object in objects {
            if object.kind != "tree" {
                if object.size > MAX_OBJECT_BYTES as u64 {
                    batch.skipped += 1;
                } else if object.size as usize > BATCH_BYTES - bytes {
                    break;
                } else {
                    bytes += object.size as usize;
                    selected.push(object);
                }
            }
            batch.checked += 1;
        }
        self.inspect_history_objects(&lock.file, deadline, &selected, None, &mut batch.findings)
            .await?;
        Ok(batch)
    }

    pub async fn clear_secret_history(&self, lock: &SecretHistoryLock) -> Result<()> {
        self.check_secret_history_lock(lock)?;
        self.clear_history(Instant::now() + CLEANUP_TIMEOUT, lock)
            .await
    }

    /// Scan the current refs within the synchronous API's time and output limits.
    pub async fn scan_current_secret_history(&self) -> Result<HistoryScanResult> {
        self.require_live_objects()?;
        let deadline = Instant::now() + SCAN_TIMEOUT;
        let mut findings = Vec::new();
        let reason = match timeout_at(deadline, acquire_scan_slot(&self.root)).await {
            Ok(Ok(slot)) => self
                .scan_current_history(&Arc::new(slot), deadline, &mut findings)
                .await
                .err()
                .map(|error| {
                    error
                        .downcast_ref::<HistoryStop>()
                        .map_or("unavailable", HistoryStop::reason)
                }),
            Ok(Err(_)) => Some("unavailable"),
            Err(_) => Some("timeout"),
        };
        Ok(HistoryScanResult {
            complete: reason.is_none(),
            reason,
            findings,
        })
    }

    async fn scan_current_history(
        &self,
        slot: &Arc<File>,
        deadline: Instant,
        findings: &mut Vec<SecretFinding>,
    ) -> Result<()> {
        let mut ids = Vec::new();
        let traversal = self
            .history_git(
                slot,
                deadline,
                &[
                    "rev-list",
                    "--objects",
                    "--no-object-names",
                    "--branches",
                    "--tags",
                ],
                None,
                async |mut stdout| {
                    let mut line = Vec::new();
                    while read_line(&mut stdout, &mut line).await? {
                        if ids.len() == MAX_OBJECTS {
                            return Err(HistoryStop::Limit.into());
                        }
                        ids.push(object_id(&line)?);
                    }
                    Ok(())
                },
            )
            .await;
        let reached_object_limit = matches!(
            traversal
                .as_ref()
                .err()
                .and_then(|error| error.downcast_ref()),
            Some(HistoryStop::Limit)
        );
        if !reached_object_limit {
            traversal?;
        }

        let mut bytes = 0;
        for ids in ids.chunks(BATCH_OBJECTS) {
            let objects = self.history_objects(slot, deadline, ids).await?;
            let mut selected = Vec::new();
            let mut reached_byte_limit = false;
            for object in objects {
                if object.size > MAX_OBJECT_BYTES as u64
                    || object.size > (MAX_SCAN_BYTES - bytes) as u64
                {
                    reached_byte_limit = true;
                    break;
                }
                // Count tree object bytes against the synchronous scan limit.
                bytes += object.size as usize;
                if object.kind != "tree" {
                    selected.push(object);
                }
            }
            self.inspect_history_objects(slot, deadline, &selected, Some(MAX_FINDINGS), findings)
                .await?;
            if reached_byte_limit {
                return Err(HistoryStop::Limit.into());
            }
        }
        if reached_object_limit {
            return Err(HistoryStop::Limit.into());
        }
        Ok(())
    }

    fn check_secret_history_lock(&self, lock: &SecretHistoryLock) -> Result<()> {
        self.require_live_objects()?;
        ensure!(
            self.id == lock.id && self.root == lock.root,
            "wrong repository secret history lock"
        );
        Ok(())
    }

    async fn clear_history(&self, deadline: Instant, lock: &SecretHistoryLock) -> Result<()> {
        manifest::clear(&self.path, deadline).await?;
        let tips = self
            .history_tips(deadline, lock, &[HISTORY_REF_PREFIX])
            .await?;
        self.update_history_refs(deadline, lock, &tips, false).await
    }
}

fn ensure_time(deadline: Instant) -> Result<()> {
    if Instant::now() >= deadline {
        return Err(HistoryStop::Timeout.into());
    }
    Ok(())
}

async fn before<T>(deadline: Instant, future: impl Future<Output = Result<T>>) -> Result<T> {
    timeout_at(deadline, future)
        .await
        .map_err(|_| HistoryStop::Timeout)?
}
