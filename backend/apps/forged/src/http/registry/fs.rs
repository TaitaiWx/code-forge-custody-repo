use std::{
    fs::{File, TryLockError},
    path::Path,
};

use anyhow::{Context, Result};

pub(super) const BLOB_GC_LOCK: &str = ".blob-gc.lock";
pub(super) const MAINTENANCE_LOCK: &str = ".maintenance.lock";

pub(super) fn valid_upload_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|byte| matches!(byte, b'0'..=b'9' | b'a'..=b'f'))
}

pub(super) use crate::object_storage::open_regular;

pub(super) async fn open_lock(root: &Path, name: &str) -> Result<File> {
    let path = root.join(name);
    tokio::task::spawn_blocking(move || open_regular(&path, true))
        .await
        .context("join registry lock open")?
        .context("open registry lock")
}

pub(super) async fn try_exclusive_lock(root: &Path, name: &str) -> Result<Option<File>> {
    let file = open_lock(root, name).await?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(error) => Err(error).context("lock registry volume for maintenance"),
    }
}
