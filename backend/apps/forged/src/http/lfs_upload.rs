mod resume;
pub(super) use resume::resume;
use std::{path::Path, time::Duration};

use axum::{
    Json,
    body::Body,
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_store::{Identity, LfsUploadError, LfsUploadMode, ReadableRepository, lfs_object_key};
use futures_util::TryStreamExt;
use sha2::{Digest, Sha256};
use tempfile::TempPath;
use tokio::io::{AsyncWriteExt, BufWriter};
use tokio::sync::OwnedSemaphorePermit;

use super::{api_error, git_error, repository::RepositoryState, writes_unavailable};
use crate::object_storage::{LocalStage, lfs_local_root, stage_local};

pub(super) const MAX_UPLOAD_BYTES: u64 = 5 << 30;
const MAX_UPLOAD_TIME: Duration = Duration::from_secs(2 * 60 * 60);
const UPLOAD_IDLE_TIME: Duration = Duration::from_secs(60);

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
    let length = request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok()?.parse::<u64>().ok())
        .unwrap_or_default();
    if length > MAX_UPLOAD_BYTES {
        return upload_too_large();
    }
    let group = state.lfs_writes.join(object_key.clone());
    let (leader, shared) = match tokio::time::timeout(Duration::from_secs(20), group.lock()).await {
        Ok(published) if *published => (None, true),
        Ok(leader) => (Some(leader), false),
        Err(_) => (None, false),
    };
    let permits = if shared {
        1
    } else {
        length.div_ceil(1 << 20).max(1) as u32
    };
    let Ok(budget) = state.lfs_spool.clone().try_acquire_many_owned(permits) else {
        return spool_busy();
    };
    let new_object = if shared {
        false
    } else {
        match state.store.lfs_object(repo.id, oid).await {
            Ok(None) => true,
            Ok(Some(object)) if state.s3.is_some() || !object.location.starts_with("s3:") => false,
            _ => return super::lfs::storage_unavailable(),
        }
    };

    let local_root = lfs_local_root(&state.data_dir);
    let local = if state.s3.is_none() {
        object_key
            .strip_prefix("lfs/")
            .map(|key| (local_root.as_path(), key))
    } else {
        None
    };
    let staged = match tokio::time::timeout(
        MAX_UPLOAD_TIME,
        stage(request.into_body(), oid, local, budget, shared),
    )
    .await
    {
        Ok(Ok(staged)) => staged,
        Ok(Err(response)) => return response,
        Err(_) => return git_error(StatusCode::REQUEST_TIMEOUT, "LFS upload timed out"),
    };
    let oid = oid.to_owned();
    let result = uploads
        .spawn(publish(
            state.clone(),
            repo.id,
            writer,
            oid,
            object_key.clone(),
            staged,
            new_object,
        ))
        .await;
    if let Some(mut published) = leader
        && result
            .as_ref()
            .is_ok_and(|response| response.status().is_success())
    {
        state.lfs_writes.seal(&object_key, &group);
        *published = true;
    }
    match result {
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
    _budget: OwnedSemaphorePermit,
}

enum StagedData {
    Verified,
    Local(LocalStage),
    Remote(TempPath),
}

async fn stage(
    body: Body,
    oid: &str,
    local: Option<(&Path, &str)>,
    mut budget: OwnedSemaphorePermit,
    shared: bool,
) -> Result<Staged, Response> {
    let (data, file) = if shared {
        (StagedData::Verified, None)
    } else if let Some((root, key)) = local {
        let (stage, file) = stage_local(root, key).await.map_err(stage_file_error)?;
        (StagedData::Local(stage), Some(file))
    } else {
        let file = tokio::task::spawn_blocking(tempfile::NamedTempFile::new)
            .await
            .map_err(stage_file_error)?
            .map_err(stage_file_error)?;
        let (file, path) = file.into_parts();
        (
            StagedData::Remote(path),
            Some(tokio::fs::File::from_std(file)),
        )
    };
    let mut file = file.map(|file| BufWriter::with_capacity(128 * 1024, file));
    let mut digest = Sha256::new();
    let mut body = body.into_data_stream();
    let mut size = 0;
    while let Some(bytes) = tokio::time::timeout(UPLOAD_IDLE_TIME, body.try_next())
        .await
        .map_err(|_| git_error(StatusCode::REQUEST_TIMEOUT, "LFS upload timed out"))?
        .map_err(|_| git_error(StatusCode::BAD_REQUEST, "could not read LFS upload"))?
    {
        size += bytes.len() as u64;
        if size > MAX_UPLOAD_BYTES {
            return Err(upload_too_large());
        }
        if let Some(file) = &mut file {
            if !super::repository::extend_spool(&mut budget, size) {
                return Err(spool_busy());
            }
            file.write_all(&bytes).await.map_err(stage_file_error)?;
        }
        digest.update(&bytes);
    }
    if hex::encode(digest.finalize()) != oid {
        return Err(git_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "LFS object SHA-256 mismatch",
        ));
    }
    if let Some(mut file) = file {
        file.flush().await.map_err(stage_file_error)?;
        if matches!(data, StagedData::Local(_)) {
            file.get_ref().sync_all().await.map_err(stage_file_error)?;
        }
    }
    Ok(Staged {
        data,
        size,
        _budget: budget,
    })
}

async fn publish(
    state: RepositoryState,
    repo_id: i64,
    writer_id: i64,
    oid: String,
    key: String,
    staged: Staged,
    new_object: bool,
) -> Response {
    let _lock = match forged_git::lock_lfs_publication(
        state.repositories(),
        repo_id,
        &oid,
        UPLOAD_IDLE_TIME,
    )
    .await
    {
        Ok(lock) => lock,
        Err(error) => {
            eprintln!("could not lock LFS publication: {error:#}");
            return super::lfs::storage_unavailable();
        }
    };
    let location = if state.s3.is_some() {
        format!("s3:{key}")
    } else {
        key.clone()
    };
    let mode = match staged.data {
        StagedData::Verified => LfsUploadMode::Verify(&location),
        _ if new_object => LfsUploadMode::Create(&location),
        _ => LfsUploadMode::Replace,
    };
    let reservation = match state
        .store
        .reserve_lfs_upload(repo_id, writer_id, &oid, staged.size as i64, mode)
        .await
    {
        Ok(Some(reservation)) => reservation,
        Ok(None) => return StatusCode::OK.into_response(),
        Err(error) => return reservation_error(error),
    };
    match tokio::time::timeout(reservation.remaining(), publish_bytes(&state, &key, staged)).await {
        Ok(Ok(())) => (),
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

async fn publish_bytes(state: &RepositoryState, key: &str, staged: Staged) -> anyhow::Result<()> {
    match staged.data {
        StagedData::Verified => anyhow::bail!("verified LFS upload cannot publish bytes"),
        StagedData::Remote(path) => {
            let s3 = state
                .s3
                .as_ref()
                .ok_or_else(|| anyhow::anyhow!("S3 is not configured"))?;
            s3.put(key, path.as_ref(), staged.size).await
        }
        StagedData::Local(stage) => {
            stage.publish().await?;
            Ok(())
        }
    }
}

async fn cancel(state: &RepositoryState, reservation: &forged_store::LfsUploadReservation) {
    if let Err(error) = state.store.cancel_lfs_upload(reservation).await {
        eprintln!("could not release LFS upload reservation: {error:#}");
    }
}

fn spool_busy() -> Response {
    let mut response = git_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "LFS staging capacity exhausted",
    );
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, header::HeaderValue::from_static("2"));
    response
}

#[tokio::test]
async fn concurrent_copy_verifies_all_bytes_without_allocating_a_file() {
    let quota = std::sync::Arc::new(tokio::sync::Semaphore::new(1));
    let reserve = || quota.clone().try_acquire_owned().unwrap();
    let body = vec![31; (1 << 20) + 1];
    let oid = hex::encode(Sha256::digest(&body));
    let staged = stage(Body::from(body), &oid, None, reserve(), true)
        .await
        .unwrap();
    assert!(matches!(staged.data, StagedData::Verified));
    assert_eq!(staged.size, (1 << 20) + 1);
    drop(staged);
    let result = stage(Body::from("corrupt"), &oid, None, reserve(), true).await;
    assert!(
        matches!(result, Err(response) if response.status() == StatusCode::UNPROCESSABLE_ENTITY)
    );
    assert_eq!(quota.available_permits(), 1);
}

#[tokio::test]
async fn staging_budget_tracks_live_bytes_and_releases_failed_uploads() {
    let quota = std::sync::Arc::new(tokio::sync::Semaphore::new(2));
    let reserve = || quota.clone().try_acquire_owned().unwrap();
    let body = vec![42; 1 + (1 << 20)];
    let oid = hex::encode(Sha256::digest(&body));
    let competing = reserve();
    let result = stage(Body::from(body.clone()), &oid, None, reserve(), false).await;
    assert!(
        matches!(result, Err(response) if response.status() == StatusCode::SERVICE_UNAVAILABLE && response.headers()[header::RETRY_AFTER] == "2")
    );
    assert_eq!(quota.available_permits(), 1);
    drop(competing);
    let staged = stage(Body::from(body), &oid, None, reserve(), false)
        .await
        .unwrap();
    assert_eq!(quota.available_permits(), 0);
    drop(staged);
    assert!(
        stage(Body::empty(), &oid, None, reserve(), false)
            .await
            .is_err()
    );
    assert_eq!(quota.available_permits(), 2);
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
