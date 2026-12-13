use std::{
    fs::{OpenOptions, TryLockError},
    io::SeekFrom,
    path::{Path, PathBuf},
};

use anyhow::{Context, ensure};
use axum::{
    http::{HeaderName, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_store::{OciUploadChange, RegistryFile};
use sha2::{Digest, Sha256};
use tokio::{
    fs::File,
    io::{AsyncReadExt, AsyncSeekExt},
};

use super::{
    Error, RepositoryState,
    write::{Coordinates, Publisher, WriteError, blob_created},
};
use crate::http::registry::upload::{self, BlobSource, Staged};

const UPLOAD_UUID: HeaderName = HeaderName::from_static("docker-upload-uuid");

pub(super) enum Mutation {
    Status,
    Cancel,
    Append {
        staged: Staged,
        range: Option<String>,
        expected: Option<String>,
    },
}

pub(super) fn range(size: i64) -> HeaderValue {
    format!("0-{}", size.saturating_sub(1).max(0))
        .parse()
        .expect("valid upload range")
}

pub(super) fn status(target: &Coordinates, id: &str, size: i64, status: StatusCode) -> Response {
    (
        status,
        [
            (
                header::LOCATION,
                target
                    .url(&format!("/blobs/uploads/{id}"))
                    .parse()
                    .expect("valid upload URL"),
            ),
            (UPLOAD_UUID, id.parse().expect("valid upload ID")),
            (header::RANGE, range(size)),
        ],
    )
        .into_response()
}

pub(super) async fn change(
    state: &RepositoryState,
    target: &Coordinates,
    publisher: &Publisher,
    package: i64,
    id: &str,
    mutation: Mutation,
) -> Result<Response, WriteError> {
    let actor = publisher.actor.id;
    let stored = state
        .store
        .oci_upload_size(id, package, actor)
        .await?
        .ok_or(WriteError::UploadUnknown)?;
    let root = state.data_dir.join("registry");
    let canceling = matches!(mutation, Mutation::Cancel);
    let mut file = SessionFile::lock(&root, id, stored == 0 || canceling).await?;
    let offset = state
        .store
        .change_oci_upload(
            target.target(""),
            id,
            package,
            actor,
            publisher.credential.proof(),
            OciUploadChange::Bind,
        )
        .await?;
    if !canceling {
        file.reconcile(offset).await?;
    }
    match mutation {
        Mutation::Status => Ok(status(target, id, offset, StatusCode::NO_CONTENT)),
        Mutation::Cancel => {
            state
                .store
                .change_oci_upload(
                    target.target(""),
                    id,
                    package,
                    actor,
                    publisher.credential.proof(),
                    OciUploadChange::Cancel,
                )
                .await?;
            file.remove().await;
            Ok(StatusCode::NO_CONTENT.into_response())
        }
        Mutation::Append {
            staged,
            range,
            expected,
        } => {
            let source = staged.source();
            let size = offset
                .checked_add(source.size)
                .ok_or(WriteError::Offset(offset))?;
            if (expected.is_none() || source.size != 0)
                && range
                    .as_deref()
                    .is_some_and(|value| !valid_range(value, offset, size))
            {
                return Err(WriteError::Offset(offset));
            }
            if let Err(error) = file.append(&source, offset).await {
                file.truncate(offset).await?;
                return Err(error.into());
            }
            if let Some(expected) = expected {
                let result = finish(
                    state,
                    target,
                    publisher,
                    &mut file,
                    (id, package, offset),
                    size,
                    &expected,
                )
                .await;
                if result.is_ok() {
                    file.remove().await;
                    return result;
                }
                // If commit succeeded before the connection was lost, the session
                // is gone and the installed blob is authoritative.
                reset_if_unchanged(state, &mut file, id, package, actor, offset).await?;
                result
            } else {
                let result = state
                    .store
                    .change_oci_upload(
                        target.target(""),
                        id,
                        package,
                        actor,
                        publisher.credential.proof(),
                        OciUploadChange::Advance { offset, size },
                    )
                    .await;
                if result.is_err() {
                    reset_if_unchanged(state, &mut file, id, package, actor, offset).await?;
                }
                Ok(status(target, id, result?, StatusCode::ACCEPTED))
            }
        }
    }
}

async fn reset_if_unchanged(
    state: &RepositoryState,
    file: &mut SessionFile,
    id: &str,
    package: i64,
    actor: i64,
    offset: i64,
) -> Result<(), WriteError> {
    if state
        .store
        .oci_upload_size(id, package, actor)
        .await
        .is_ok_and(|size| size == Some(offset))
    {
        file.truncate(offset).await?;
    }
    Ok(())
}

async fn finish(
    state: &RepositoryState,
    target: &Coordinates,
    publisher: &Publisher,
    file: &mut SessionFile,
    session: (&str, i64, i64),
    size: i64,
    expected: &str,
) -> Result<Response, WriteError> {
    let digest = file.digest(size).await?;
    if digest != expected {
        return Err(WriteError::InvalidDigest);
    }
    let source = BlobSource {
        path: &file.path,
        digest: &digest,
        size,
    };
    publish_blob(state, target, publisher, source, Some(session)).await?;
    Ok(blob_created(target, &digest))
}

pub(super) async fn publish_blob(
    state: &RepositoryState,
    target: &Coordinates,
    publisher: &Publisher,
    source: BlobSource<'_>,
    session: Option<(&str, i64, i64)>,
) -> Result<(), WriteError> {
    let root = state.data_dir.join("registry");
    let _gc = upload::publication_lock(&root).await?;
    let file = RegistryFile {
        target: target.target(""),
        digest: source.digest,
        size: source.size,
    };
    let pending = state
        .store
        .prepare_oci_blob(
            file,
            session,
            publisher.actor.id,
            publisher.credential.proof(),
        )
        .await?;
    upload::install_and_commit(&state.store, &root, source, pending).await?;
    Ok(())
}

fn valid_range(value: &str, offset: i64, size: i64) -> bool {
    let Some((start, end)) = value.split_once('-') else {
        return false;
    };
    size > offset && start.parse::<i64>() == Ok(offset) && end.parse::<i64>() == Ok(size - 1)
}

struct SessionFile {
    file: File,
    path: PathBuf,
}

impl SessionFile {
    async fn lock(root: &Path, id: &str, allow_create: bool) -> Result<Self, WriteError> {
        let directory = root.join("uploads");
        let path = directory.join(format!("session-{id}"));
        let retained = path.clone();
        let file = tokio::task::spawn_blocking(move || -> Result<_, WriteError> {
            if allow_create {
                std::fs::create_dir_all(&directory).context("create registry session directory")?;
            }
            if !std::fs::symlink_metadata(&directory)
                .context("inspect registry session directory")?
                .is_dir()
            {
                return Err(Error::Unavailable.into());
            }
            let mut options = OpenOptions::new();
            options
                .read(true)
                .write(true)
                .create(allow_create)
                .truncate(false);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                options
                    .mode(0o600)
                    .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
            }
            let handle = options.open(path).context("open scoped OCI upload file")?;
            if !handle
                .metadata()
                .context("inspect scoped OCI upload file")?
                .is_file()
            {
                return Err(Error::Unavailable.into());
            }
            match handle.try_lock() {
                Ok(()) => {
                    if allow_create {
                        std::fs::File::open(&directory)
                            .and_then(|dir| dir.sync_all())
                            .context("sync OCI upload directory")?;
                        if let Some(parent) = directory.parent() {
                            std::fs::File::open(parent)
                                .and_then(|dir| dir.sync_all())
                                .context("sync registry directory")?;
                        }
                    }
                    Ok(handle)
                }
                Err(TryLockError::WouldBlock) => Err(WriteError::Busy),
                Err(error) => Err(anyhow::Error::from(error)
                    .context("lock OCI session")
                    .into()),
            }
        })
        .await
        .context("join OCI session lock")??;
        Ok(Self {
            file: File::from_std(file),
            path: retained,
        })
    }

    async fn reconcile(&mut self, offset: i64) -> anyhow::Result<()> {
        let actual = self
            .file
            .metadata()
            .await
            .context("read OCI upload size")?
            .len();
        let recorded = u64::try_from(offset).context("invalid recorded OCI upload size")?;
        ensure!(
            actual >= recorded,
            "OCI session file is shorter than the recorded offset"
        );
        if actual > recorded {
            self.truncate(offset).await?;
        }
        Ok(())
    }

    async fn truncate(&mut self, offset: i64) -> anyhow::Result<()> {
        self.file
            .set_len(u64::try_from(offset).context("invalid OCI upload offset")?)
            .await?;
        self.file
            .sync_all()
            .await
            .context("sync recovered OCI upload offset")
    }

    async fn append(&mut self, chunk: &BlobSource<'_>, offset: i64) -> anyhow::Result<()> {
        let mut source = File::open(chunk.path)
            .await
            .context("open staged OCI upload chunk")?;
        self.file
            .seek(SeekFrom::Start(
                u64::try_from(offset).context("invalid OCI upload offset")?,
            ))
            .await?;
        let written = tokio::io::copy(&mut source, &mut self.file)
            .await
            .context("append staged OCI upload chunk")?;
        ensure!(
            i64::try_from(written) == Ok(chunk.size),
            "staged OCI chunk size changed"
        );
        self.file.sync_all().await.context("sync OCI chunk")
    }

    async fn digest(&mut self, size: i64) -> anyhow::Result<String> {
        self.file.seek(SeekFrom::Start(0)).await?;
        let size = u64::try_from(size).context("invalid complete OCI upload size")?;
        let mut reader = (&mut self.file).take(size);
        let mut buffer = vec![0u8; 64 * 1024];
        let mut hasher = Sha256::new();
        loop {
            let len = reader.read(&mut buffer).await.context("hash OCI upload")?;
            if len == 0 {
                break;
            }
            hasher.update(&buffer[..len]);
        }
        ensure!(
            reader.limit() == 0,
            "OCI upload ended before its recorded size"
        );
        Ok(format!("sha256:{}", hex::encode(hasher.finalize())))
    }

    async fn remove(self) {
        if let Err(error) = tokio::fs::remove_file(&self.path).await
            && error.kind() != std::io::ErrorKind::NotFound
        {
            eprintln!("could not remove completed OCI upload: {error}");
        }
    }
}
