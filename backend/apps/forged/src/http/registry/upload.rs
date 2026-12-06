use std::{
    fs::{File, TryLockError},
    path::Path,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use axum::{
    body::Body,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use forged_store::{
    PendingRegistryFile, RegistryFile, RegistryPublishCredential, RegistryPublishError,
    RegistryTarget, Store,
};
use futures_util::StreamExt;
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;
use tokio::{
    fs::File as AsyncFile,
    io::{AsyncWriteExt, BufWriter},
    time::{sleep, timeout},
};

use super::{Error, blob, fs, private_response};
use crate::object_storage::{open_local, publish_local};

pub(super) struct Staged {
    file: NamedTempFile,
    digest: String,
    size: i64,
}

#[derive(Clone, Copy)]
pub(super) struct BlobSource<'a> {
    pub path: &'a Path,
    pub digest: &'a str,
    pub size: i64,
}

impl Staged {
    pub(super) fn source(&self) -> BlobSource<'_> {
        BlobSource {
            path: self.file.path(),
            digest: &self.digest,
            size: self.size,
        }
    }
}

pub(super) async fn stage(root: &Path, body: Body) -> Result<Staged, Error> {
    let mut staging = StagingWriter::new(root).await?;
    let mut stream = body.into_data_stream();
    while let Some(chunk) = stream.next().await {
        staging.write(&chunk.map_err(|_| Error::Invalid)?).await?;
    }
    staging.finish().await
}

pub(super) struct StagingWriter {
    temporary: NamedTempFile,
    writer: BufWriter<AsyncFile>,
    digest: Sha256,
    size: i64,
}

impl StagingWriter {
    pub(super) async fn new(root: &Path) -> Result<Self, Error> {
        let uploads = root.join("uploads");
        let (temporary, file) = tokio::task::spawn_blocking(move || -> Result<_> {
            std::fs::create_dir_all(&uploads)?;
            ensure!(
                std::fs::symlink_metadata(&uploads)?.is_dir(),
                "invalid registry uploads directory"
            );
            let temp = tempfile::Builder::new()
                .prefix("blob-")
                .tempfile_in(&uploads)?;
            temp.as_file().try_lock()?;
            let file = tokio::fs::File::from_std(temp.reopen()?);
            Ok((temp, file))
        })
        .await
        .context("join registry upload preparation")??;
        Ok(Self {
            temporary,
            writer: BufWriter::new(file),
            digest: Sha256::new(),
            size: 0,
        })
    }

    pub(super) async fn write(&mut self, bytes: &[u8]) -> Result<(), Error> {
        self.size = self
            .size
            .checked_add(bytes.len() as i64)
            .ok_or(Error::Invalid)?;
        self.writer
            .write_all(bytes)
            .await
            .context("stage registry payload")?;
        self.digest.update(bytes);
        Ok(())
    }

    pub(super) async fn finish(mut self) -> Result<Staged, Error> {
        self.writer
            .flush()
            .await
            .context("flush staged registry payload")?;
        self.writer
            .into_inner()
            .sync_all()
            .await
            .context("sync staged registry payload")?;
        Ok(Staged {
            file: self.temporary,
            digest: format!("sha256:{}", hex::encode(self.digest.finalize())),
            size: self.size,
        })
    }
}

pub(super) async fn publish(
    store: &Store,
    root: &Path,
    target: RegistryTarget<'_>,
    staged: Staged,
    metadata: &str,
    actor: i64,
    credential: RegistryPublishCredential<'_>,
) -> Result<(), RegistryPublishError> {
    let _gc = publication_lock(root).await?;
    let file = RegistryFile {
        target,
        digest: &staged.digest,
        size: staged.size,
    };
    let pending = store
        .prepare_registry_file(file, metadata, actor, credential)
        .await?;
    install_and_commit(store, root, staged.source(), pending).await
}

/// The caller retains the shared registry GC lock for the complete publication.
pub(super) async fn install_and_commit(
    store: &Store,
    root: &Path,
    source: BlobSource<'_>,
    pending: PendingRegistryFile,
) -> Result<(), RegistryPublishError> {
    install_batch_and_commit(store, root, &[source], pending).await
}

pub(super) async fn install_batch_and_commit(
    store: &Store,
    root: &Path,
    sources: &[BlobSource<'_>],
    pending: PendingRegistryFile,
) -> Result<(), RegistryPublishError> {
    let mut installed = Vec::new();
    for &source in sources {
        let key = blob::key(source.digest).context("invalid staged registry digest")?;
        match install(root, &key, &source).await {
            Ok(false) => {}
            Ok(true) => installed.push((key, source)),
            Err(error) => {
                drop(pending);
                installed.push((key, source));
                register_installed(store, root, installed).await;
                return Err(error.into());
            }
        }
    }
    if let Err(error) = pending.commit().await {
        register_installed(store, root, installed).await;
        return Err(error.into());
    }
    Ok(())
}

async fn install(root: &Path, key: &str, source: &BlobSource<'_>) -> Result<bool> {
    let installed = publish_local(root, key, source.path, false)
        .await
        .context("install registry blob")?;
    if !installed {
        let presence = open_local(root, key)
            .await
            .context("verify existing registry blob")?;
        ensure!(
            presence.is_some_and(|(_, size)| i64::try_from(size) == Ok(source.size)),
            "existing registry blob has the wrong size"
        );
    }
    Ok(installed)
}

async fn register_installed(store: &Store, root: &Path, installed: Vec<(String, BlobSource<'_>)>) {
    for (key, source) in installed {
        register_if_present(store, root, &key, &source).await;
    }
}

async fn register_if_present(store: &Store, root: &Path, key: &str, source: &BlobSource<'_>) {
    if open_local(root, key)
        .await
        .is_ok_and(|file| file.is_some_and(|(_, size)| i64::try_from(size) == Ok(source.size)))
        && let Err(error) = store
            .register_unreferenced_registry_blob(source.digest, source.size)
            .await
    {
        eprintln!("could not record unreferenced registry blob: {error:#}");
    }
}

pub(super) async fn publication_lock(root: &Path) -> Result<File> {
    let lock = fs::open_lock(root, fs::BLOB_GC_LOCK).await?;
    timeout(Duration::from_secs(5), async {
        loop {
            match lock.try_lock_shared() {
                Ok(()) => return Ok(lock),
                Err(TryLockError::WouldBlock) => sleep(Duration::from_millis(50)).await,
                Err(error) => return Err(error).context("lock registry for publication"),
            }
        }
    })
    .await
    .context("wait for registry garbage collection")?
}

pub(super) fn upload_error(error: RegistryPublishError) -> Response {
    match error {
        RegistryPublishError::Denied => forbidden(),
        RegistryPublishError::UploadMissing | RegistryPublishError::ReferenceMissing => {
            Error::Missing.into_response()
        }
        RegistryPublishError::Conflict => private_response(
            (StatusCode::CONFLICT, "package version already exists").into_response(),
        ),
        RegistryPublishError::Invalid => Error::Invalid.into_response(),
        RegistryPublishError::QuotaExceeded => private_response(
            (
                StatusCode::INSUFFICIENT_STORAGE,
                "organization storage quota exceeded",
            )
                .into_response(),
        ),
        RegistryPublishError::Unavailable(error) => Error::from(error).into_response(),
    }
}

pub(super) fn forbidden() -> Response {
    private_response((StatusCode::FORBIDDEN, "package write access required").into_response())
}
