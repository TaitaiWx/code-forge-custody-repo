use crate::{PERSONAL_MIRROR_LOCKS, open_git_lock, read_process::wait_for_git_lock};
use anyhow::{Context, Result};
use fs2::FileExt;
use std::{fs::File, io, path::Path, time::Duration};

const PUSH_MIRROR_LOCKS: &str = ".forged-push-mirrors";

/// Acquire the exclusive push-mirror lock if no replica currently holds it.
pub async fn try_lock_push_mirror(root: &Path, id: i64) -> Result<Option<File>> {
    let lock = open_mirror_lock(root, PUSH_MIRROR_LOCKS, id).await?;
    match FileExt::try_lock_exclusive(&lock) {
        Ok(()) => Ok(Some(lock)),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error).context("lock push mirror"),
    }
}

/// Serialize a mirror change with synchronization on the shared Git volume.
pub async fn lock_push_mirror(root: &Path, id: i64, timeout: Duration) -> Result<File> {
    let lock = open_mirror_lock(root, PUSH_MIRROR_LOCKS, id).await?;
    wait_for_git_lock(&lock, timeout, FileExt::try_lock_exclusive)
        .await
        .context("lock push mirror")?;
    Ok(lock)
}

/// Hold the owner's shared mirror lock while synchronization is in flight.
pub async fn lock_personal_mirrors_for_read(
    root: &Path,
    user_id: i64,
    timeout: Duration,
) -> Result<File> {
    let lock = open_mirror_lock(root, PERSONAL_MIRROR_LOCKS, user_id).await?;
    wait_for_git_lock(&lock, timeout, FileExt::try_lock_shared)
        .await
        .context("lock personal mirrors for reading")?;
    Ok(lock)
}

async fn open_mirror_lock(root: &Path, namespace: &'static str, id: i64) -> Result<File> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || open_git_lock(&root, namespace, id))
        .await?
        .context("open mirror lock")
}
