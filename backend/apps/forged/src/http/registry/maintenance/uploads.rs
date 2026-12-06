use std::{
    fs::{File, Metadata, TryLockError},
    io,
    path::Path,
    time::SystemTime,
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, Utc};
use forged_store::Store;
use tokio_util::sync::CancellationToken;

use super::{PAGE, running};
use crate::{http::registry::fs, object_storage::remove_local};

pub(super) async fn expire(
    store: &Store,
    root: &Path,
    before: DateTime<Utc>,
    stop: &CancellationToken,
) -> Result<()> {
    let uploads = root.join("uploads");
    let available = match tokio::fs::symlink_metadata(&uploads).await {
        Ok(metadata) => {
            ensure!(metadata.is_dir(), "invalid registry uploads directory");
            true
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => false,
        Err(error) => return Err(error).context("inspect registry uploads directory"),
    };
    let mut after = String::new();
    loop {
        running(stop)?;
        let page = store.expired_registry_uploads(before, &after, PAGE).await?;
        if page.is_empty() {
            break;
        }
        for id in page {
            running(stop)?;
            if let Err(error) = expire_session(store, root, before, &id, available).await {
                eprintln!("could not expire registry upload: {error:#}");
            }
            after = id;
        }
    }
    store.expire_registry_blob_links(before).await?;
    if available {
        sweep_staged_files(store, root, before.into(), stop).await?;
    }
    Ok(())
}

async fn expire_session(
    store: &Store,
    root: &Path,
    before: DateTime<Utc>,
    id: &str,
    available: bool,
) -> Result<()> {
    if !available || !fs::valid_upload_id(id) {
        store.expire_registry_upload(id, before).await?;
        return Ok(());
    }
    let name = format!("session-{id}");
    let path = root.join("uploads").join(&name);
    let file = match try_lock_file(&path).await? {
        UploadLock::Busy => return Ok(()),
        UploadLock::Missing => {
            store.expire_registry_upload(id, before).await?;
            return Ok(());
        }
        UploadLock::Held(file) => file,
    };
    if store.expire_registry_upload(id, before).await? {
        remove_if_stale(root, &name, &file, before.into()).await?;
    }
    Ok(())
}

async fn sweep_staged_files(
    store: &Store,
    root: &Path,
    before: SystemTime,
    stop: &CancellationToken,
) -> Result<()> {
    let mut files = tokio::fs::read_dir(root.join("uploads"))
        .await
        .context("list registry staging files")?;
    while let Some(entry) = files.next_entry().await? {
        running(stop)?;
        if !entry.file_type().await?.is_file() {
            continue;
        }
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let session = name
            .strip_prefix("session-")
            .filter(|id| fs::valid_upload_id(id));
        let temporary = name.strip_prefix("blob-").is_some_and(|suffix| {
            !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
        });
        if (session.is_none() && !temporary)
            || entry
                .metadata()
                .await
                .is_ok_and(|info| info.modified().is_ok_and(|at| at > before))
        {
            continue;
        }
        if let Err(error) = sweep_file(store, root, name, session, before).await {
            eprintln!("could not remove stale registry staging file: {error:#}");
        }
    }
    Ok(())
}

async fn sweep_file(
    store: &Store,
    root: &Path,
    name: &str,
    session: Option<&str>,
    before: SystemTime,
) -> Result<()> {
    let UploadLock::Held(file) = try_lock_file(&root.join("uploads").join(name)).await? else {
        return Ok(());
    };
    if let Some(session) = session
        && store.has_registry_upload(session).await?
    {
        return Ok(());
    }
    remove_if_stale(root, name, &file, before).await
}

enum UploadLock {
    Missing,
    Busy,
    Held(File),
}

async fn try_lock_file(path: &Path) -> Result<UploadLock> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || -> Result<UploadLock> {
        let file = match fs::open_regular(&path, false) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(UploadLock::Missing);
            }
            Err(error) => return Err(error).context("open registry staging file"),
        };
        match file.try_lock() {
            Ok(()) => Ok(UploadLock::Held(file)),
            Err(TryLockError::WouldBlock) => Ok(UploadLock::Busy),
            Err(error) => Err(error).context("lock registry staging file"),
        }
    })
    .await
    .context("join registry staging lock")?
}

async fn remove_if_stale(root: &Path, name: &str, file: &File, before: SystemTime) -> Result<()> {
    let locked = file
        .metadata()
        .context("inspect locked registry staging file")?;
    if locked.modified()? > before {
        return Ok(());
    }
    let key = format!("uploads/{name}");
    match tokio::fs::symlink_metadata(root.join(&key)).await {
        Ok(named) if named.is_file() && same_file(&locked, &named) => {
            remove_local(root, &key)
                .await
                .context("remove expired registry staging file")?;
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        Err(error) => return Err(error).context("inspect named registry staging file"),
    }
    Ok(())
}

fn same_file(locked: &Metadata, named: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        return locked.dev() == named.dev() && locked.ino() == named.ino();
    }
    #[cfg(not(unix))]
    {
        let _ = (locked, named);
        false
    }
}
