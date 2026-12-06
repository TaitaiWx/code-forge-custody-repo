use std::{
    fs::{File, OpenOptions, TryLockError},
    io,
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

pub(super) fn open_regular(path: &Path, create: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options
        .read(true)
        .write(true)
        .create(create)
        .truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::other(
            "registry lock path must be a regular file",
        ));
    }
    Ok(file)
}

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
