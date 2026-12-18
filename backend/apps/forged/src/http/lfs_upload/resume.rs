use super::{
    MAX_UPLOAD_BYTES, MAX_UPLOAD_TIME, UPLOAD_IDLE_TIME, require_upload, spool_busy,
    stage_file_error, upload, upload_too_large,
};
use crate::{
    http::{git_error, repository::RepositoryState},
    object_storage::open_regular,
};
use axum::{
    body::Body,
    extract::{Path, Request, State},
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_store::lfs_object_key;
use futures_util::TryStreamExt;
use std::{
    fs::{self, File},
    path::PathBuf,
    time::Duration,
};
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;

fn offset(status: StatusCode, position: u64, size: u64) -> Response {
    (
        status,
        [
            ("tus-resumable", "1.0.0".to_owned()),
            ("upload-length", size.to_string()),
            ("upload-offset", position.to_string()),
            ("cache-control", "no-store".to_owned()),
        ],
    )
        .into_response()
}

fn open(path: PathBuf, create: bool, size: u64, budget: usize) -> std::io::Result<Option<File>> {
    let dir = path.parent().expect("session directory");
    fs::create_dir_all(dir)?;
    let guard = open_regular(&dir.join(".lock"), true)?;
    guard.lock()?;
    if !path.try_exists()? {
        if !create {
            return Ok(None);
        }
        let mut total = size.div_ceil(1 << 20).max(1);
        let mut count = 0;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            let Some(bytes) = entry
                .file_name()
                .to_str()
                .and_then(|name| name.rsplit_once('-'))
                .and_then(|(_, s)| s.parse::<u64>().ok())
            else {
                continue;
            };
            let metadata = match entry.metadata() {
                Ok(meta) => meta,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error),
            };
            if metadata
                .modified()?
                .elapsed()
                .is_ok_and(|age| age > Duration::from_secs(86400))
                && let Ok(file) = open_regular(&entry.path(), false)
                && file.try_lock().is_ok()
            {
                fs::remove_file(entry.path())?;
                continue;
            }
            total = total.saturating_add(bytes.div_ceil(1 << 20).max(1));
            count += 1;
        }
        if total > budget as u64 || count >= 1024 {
            return Ok(None);
        }
    }
    let file = open_regular(&path, create)?;
    file.try_lock()?;
    Ok(Some(file))
}

pub(in crate::http) async fn resume(
    State(state): State<RepositoryState>,
    Path((namespace, name, oid, size)): Path<(String, String, String, u64)>,
    request: Request,
) -> Result<Response, Response> {
    let name = name
        .strip_suffix(".git")
        .ok_or_else(|| git_error(StatusCode::NOT_FOUND, "repository not found"))?;
    let (repo, actor) = state
        .authorize(request.headers(), &namespace, name, true)
        .await?;
    let (writer, _) = require_upload(&state, &repo, actor.as_ref()).await?;
    if lfs_object_key(repo.id, &oid).is_none() {
        return Err(git_error(StatusCode::BAD_REQUEST, "invalid oid"));
    }
    if size > MAX_UPLOAD_BYTES {
        return Err(upload_too_large());
    }
    if request
        .headers()
        .get("tus-resumable")
        .is_none_or(|v| v != "1.0.0")
    {
        return Err((StatusCode::PRECONDITION_FAILED, [("tus-version", "1.0.0")]).into_response());
    }
    let patch = request.method() == Method::PATCH;
    let expected = request
        .headers()
        .get("upload-offset")
        .and_then(|n| n.to_str().ok()?.parse::<u64>().ok());
    if patch
        && (expected.is_none()
            || request
                .headers()
                .get(header::CONTENT_TYPE)
                .is_none_or(|v| v != "application/offset+octet-stream"))
    {
        return Err(git_error(StatusCode::BAD_REQUEST, "invalid tus request"));
    }
    if let Some(object) = state
        .store
        .lfs_object(repo.id, &oid)
        .await
        .map_err(stage_file_error)?
    {
        if object.size != size as i64 {
            return Err(git_error(StatusCode::CONFLICT, "object size mismatch"));
        }
        return Ok(offset(
            if patch {
                StatusCode::CONFLICT
            } else {
                StatusCode::OK
            },
            size,
            size,
        ));
    }
    let path = state
        .repositories()
        .join(".forged-lfs-resume")
        .join(format!("{}-{writer}-{oid}-{size}", repo.id));
    let budget = state.lfs_resume_mib;
    let target = path.clone();
    let session = tokio::task::spawn_blocking(move || open(target, patch, size, budget))
        .await
        .map_err(stage_file_error)?
        .map_err(|error| match error.kind() {
            std::io::ErrorKind::WouldBlock => {
                git_error(StatusCode::LOCKED, "upload already in progress")
            }
            _ => stage_file_error(error),
        })?;
    let Some(session) = session else {
        return if patch {
            Err(spool_busy())
        } else {
            Ok(offset(StatusCode::OK, 0, size))
        };
    };
    let mut file = tokio::fs::File::from_std(session);
    let mut position = file
        .seek(std::io::SeekFrom::End(0))
        .await
        .map_err(stage_file_error)?;
    if position == size && size > 0 {
        position -= 1;
        file.set_len(position).await.map_err(stage_file_error)?;
        file.seek(std::io::SeekFrom::Start(position))
            .await
            .map_err(stage_file_error)?;
    }
    if !patch {
        return Ok(offset(StatusCode::OK, position, size));
    }
    if expected != Some(position) {
        return Err(offset(StatusCode::CONFLICT, position, size));
    }
    let timed_out = || git_error(StatusCode::REQUEST_TIMEOUT, "LFS upload timed out");
    let mut stream = request.into_body().into_data_stream();
    tokio::time::timeout(MAX_UPLOAD_TIME, async {
        while let Some(chunk) = tokio::time::timeout(UPLOAD_IDLE_TIME, stream.try_next())
            .await
            .map_err(|_| timed_out())?
            .map_err(stage_file_error)?
        {
            if chunk.len() as u64 > size - position {
                return Err(upload_too_large());
            }
            file.write_all(&chunk).await.map_err(stage_file_error)?;
            position += chunk.len() as u64;
        }
        file.flush().await.map_err(stage_file_error)?;
        file.sync_data().await.map_err(stage_file_error)
    })
    .await
    .map_err(|_| timed_out())??;
    if position < size {
        return Ok(offset(StatusCode::NO_CONTENT, position, size));
    }
    file.rewind().await.map_err(stage_file_error)?;
    let reader = file.try_clone().await.map_err(stage_file_error)?;
    let mut full = Request::new(Body::from_stream(ReaderStream::with_capacity(
        reader,
        128 << 10,
    )));
    full.headers_mut()
        .insert(header::CONTENT_LENGTH, size.into());
    let response = upload(state, repo, actor.as_ref(), &oid, full).await;
    if response.status().is_success() || response.status().is_client_error() {
        tokio::fs::remove_file(path)
            .await
            .map_err(stage_file_error)?;
    }
    if response.status().is_success() {
        Ok(offset(StatusCode::NO_CONTENT, size, size))
    } else {
        Err(response)
    }
}
