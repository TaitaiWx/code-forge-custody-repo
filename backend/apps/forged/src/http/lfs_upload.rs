use std::{path::Path, time::Duration};

use axum::{
    Json,
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_store::{Identity, LfsUploadError, ReadableRepository, lfs_object_key};
use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use tempfile::TempPath;
use tokio::io::AsyncWriteExt;

use super::{api_error, git_error, repository::RepositoryState, writes_unavailable};
use crate::object_storage::{LocalStage, lfs_local_root, stage_local};

const MAX_UPLOAD_BYTES: u64 = 5 << 30;

pub(super) async fn require_upload(
    state: &RepositoryState,
    repo: &ReadableRepository,
    actor: Option<&Identity>,
) -> Result<(i64, tokio_util::task::TaskTracker), Response> {
    let Some(uploads) = &state.uploads else {
        return Err(writes_unavailable());
    };
    if let Some(actor) = actor {
        if repo.is_archived {
            Err(git_error(StatusCode::FORBIDDEN, "repo is archived"))
        } else if !repo.can_write {
            Err(git_error(StatusCode::FORBIDDEN, "forbidden"))
        } else {
            if !actor.is_admin {
                match state.store.storage_maintenance_message().await {
                    Ok(None) => (),
                    Ok(Some(message)) => return Err(maintenance(message)),
                    Err(error) => {
                        eprintln!("could not read LFS maintenance settings: {error:#}");
                        return Err(super::lfs::storage_unavailable());
                    }
                }
            }
            Ok((actor.id, uploads.clone()))
        }
    } else {
        Err(git_error(StatusCode::UNAUTHORIZED, "unauthorized"))
    }
}

pub(super) async fn upload(
    state: RepositoryState,
    repo: ReadableRepository,
    actor: Option<&Identity>,
    oid: &str,
    request: Request,
) -> Response {
    let (writer, uploads) = match require_upload(&state, &repo, actor).await {
        Ok(writer) => writer,
        Err(response) => return response,
    };
    let Some(object_key) = lfs_object_key(repo.id, oid) else {
        return git_error(StatusCode::BAD_REQUEST, "invalid oid");
    };
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .is_some_and(|length| {
            length
                .to_str()
                .ok()
                .and_then(|length| length.parse::<u64>().ok())
                .is_some_and(|length| length > MAX_UPLOAD_BYTES)
        })
    {
        return upload_too_large();
    }
    if state.s3.is_none() {
        match state.store.lfs_object(repo.id, oid).await {
            Ok(None) => (),
            Ok(Some(object)) if !object.location.starts_with("s3:") => (),
            _ => return super::lfs::storage_unavailable(),
        }
    }

    let local_root = lfs_local_root(&state.data_dir);
    let local = if state.s3.is_none() {
        object_key
            .strip_prefix("lfs/")
            .map(|key| (local_root.as_path(), key))
    } else {
        None
    };
    let staged = match tokio::time::timeout(
        Duration::from_secs(60),
        stage(request.into_body(), oid, local),
    )
    .await
    {
        Ok(Ok(staged)) => staged,
        Ok(Err(response)) => return response,
        Err(_) => return git_error(StatusCode::REQUEST_TIMEOUT, "LFS upload timed out"),
    };
    let oid = oid.to_owned();
    // Once the bytes are verified, keep the reservation, publication, and
    // metadata commit together even if the client closes the response.
    match uploads
        .spawn(publish(state, repo.id, writer, oid, object_key, staged))
        .await
    {
        Ok(response) => response,
        Err(error) => {
            eprintln!("LFS publication task failed: {error}");
            git_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not publish LFS object",
            )
        }
    }
}

struct Staged {
    data: StagedData,
    size: u64,
}

enum StagedData {
    Local(LocalStage),
    Remote(TempPath),
}

async fn stage(body: Body, oid: &str, local: Option<(&Path, &str)>) -> Result<Staged, Response> {
    let (data, mut file) = if let Some((root, key)) = local {
        let (stage, file) = stage_local(root, key).await.map_err(stage_file_error)?;
        (StagedData::Local(stage), file)
    } else {
        let file = tokio::task::spawn_blocking(tempfile::NamedTempFile::new)
            .await
            .map_err(stage_file_error)?
            .map_err(stage_file_error)?;
        let (file, path) = file.into_parts();
        (StagedData::Remote(path), tokio::fs::File::from_std(file))
    };
    let mut digest = Sha256::new();
    let mut body = body.into_data_stream();
    let mut size = 0;
    while let Some(bytes) = body
        .try_next()
        .await
        .map_err(|_| git_error(StatusCode::BAD_REQUEST, "could not read LFS upload"))?
    {
        size += bytes.len() as u64;
        if size > MAX_UPLOAD_BYTES {
            return Err(upload_too_large());
        }
        digest.update(&bytes);
        file.write_all(&bytes).await.map_err(stage_file_error)?;
    }
    if !hex::encode(digest.finalize()).eq_ignore_ascii_case(oid) {
        return Err(git_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "LFS object SHA-256 mismatch",
        ));
    }
    file.flush().await.map_err(stage_file_error)?;
    if matches!(data, StagedData::Local(_)) {
        file.sync_all().await.map_err(stage_file_error)?;
    }
    Ok(Staged { data, size })
}

async fn publish(
    state: RepositoryState,
    repo_id: i64,
    writer_id: i64,
    oid: String,
    key: String,
    staged: Staged,
) -> Response {
    let reservation = match state
        .store
        .reserve_lfs_upload(repo_id, writer_id, &oid, staged.size as i64)
        .await
    {
        Ok(reservation) => reservation,
        Err(error) => return reservation_error(error),
    };
    let location =
        match tokio::time::timeout(reservation.remaining(), publish_bytes(&state, &key, staged))
            .await
        {
            Ok(Ok(location)) => location,
            Ok(Err(error)) => {
                cancel(&state, &reservation).await;
                eprintln!("LFS object storage unavailable: {error:#}");
                return super::lfs::storage_unavailable();
            }
            Err(_) => {
                cancel(&state, &reservation).await;
                return reservation_error(LfsUploadError::ReservationExpired);
            }
        };
    match state
        .store
        .finalize_lfs_upload(&reservation, &location)
        .await
    {
        Ok(()) => StatusCode::OK.into_response(),
        Err(error) => {
            cancel(&state, &reservation).await;
            reservation_error(error)
        }
    }
}

async fn publish_bytes(
    state: &RepositoryState,
    key: &str,
    staged: Staged,
) -> anyhow::Result<String> {
    match staged.data {
        StagedData::Remote(path) => {
            let s3 = state
                .s3
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("S3 is not configured"))?;
            s3.put(key, path.as_ref(), staged.size).await?;
            Ok(format!("s3:{key}"))
        }
        StagedData::Local(stage) => {
            stage.publish().await?;
            Ok(key.to_owned())
        }
    }
}

async fn cancel(state: &RepositoryState, reservation: &forged_store::LfsUploadReservation) {
    if let Err(error) = state.store.cancel_lfs_upload(reservation).await {
        eprintln!("could not release LFS upload reservation: {error:#}");
    }
}

fn upload_too_large() -> Response {
    git_error(StatusCode::PAYLOAD_TOO_LARGE, "LFS object exceeds 5 GiB")
}

fn stage_file_error(error: impl std::fmt::Display) -> Response {
    eprintln!("could not stage LFS upload: {error}");
    git_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "could not stage LFS upload",
    )
}

fn maintenance(message: String) -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn reservation_error(error: LfsUploadError) -> Response {
    match error {
        LfsUploadError::NotFound => git_error(StatusCode::NOT_FOUND, "repo not found"),
        LfsUploadError::Forbidden => git_error(StatusCode::FORBIDDEN, "forbidden"),
        LfsUploadError::Archived => git_error(StatusCode::FORBIDDEN, "repo is archived"),
        LfsUploadError::Maintenance(message) => maintenance(message),
        LfsUploadError::QuotaExceeded => {
            api_error(StatusCode::INSUFFICIENT_STORAGE, "storage quota exceeded")
        }
        LfsUploadError::ReservationExpired => api_error(
            StatusCode::CONFLICT,
            "upload reservation expired; retry the upload",
        ),
        LfsUploadError::InvalidObject => git_error(StatusCode::BAD_REQUEST, "invalid LFS object"),
        LfsUploadError::BackendChanged => super::lfs::storage_unavailable(),
        other => {
            eprintln!("LFS reservation or metadata write failed: {other}");
            git_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not commit LFS upload",
            )
        }
    }
}
