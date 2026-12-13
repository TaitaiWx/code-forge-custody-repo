use std::{path::Path, time::Duration};

use axum::{
    Json,
    body::Body,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_objectstore::{OpenedObject, S3};
use forged_store::{CiCacheEntry, PendingCacheBlob, ci_cache_blob_key};
use futures_util::TryStreamExt;
use serde_json::json;
use sha2::{Digest, Sha256};
use tempfile::TempPath;
use tokio::io::AsyncWriteExt;

use super::{api_error, private_response};
use crate::object_storage::{create_pending_local, open_recorded, remove_pending_local};

pub(super) const UPLOAD_TIMEOUT: Duration = Duration::from_secs(30 * 60);

pub(super) fn check_content_length(headers: &HeaderMap, limit: u64) -> Result<(), Response> {
    if headers
        .get(header::CONTENT_LENGTH)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.parse::<u64>().ok())
        .is_some_and(|length| length > limit)
    {
        return Err(too_large(limit));
    }
    Ok(())
}

pub(super) async fn stage(
    body: Body,
    limit: u64,
    data_dir: &Path,
    pending: &PendingCacheBlob,
) -> Result<(Option<TempPath>, u64, String), Response> {
    let location = pending.location();
    if location.starts_with("s3:") {
        let file = tokio::task::spawn_blocking(tempfile::NamedTempFile::new)
            .await
            .map_err(|_| unavailable())?
            .map_err(|_| unavailable())?;
        let (file, path) = file.into_parts();
        let mut file = tokio::fs::File::from_std(file);
        let (size, sha256) = write_body(body, &mut file, limit).await?;
        return Ok((Some(path), size, sha256));
    }
    let mut local = create_pending_local(data_dir, location, pending.expires_at())
        .await
        .map_err(|_| unavailable())?;
    match write_body(body, &mut local.file, limit).await {
        Ok((size, sha256)) => {
            local.sync().await.map_err(|_| unavailable())?;
            Ok((None, size, sha256))
        }
        Err(error) => {
            // Release the file lock before removing a partial request body.
            drop(local);
            let _ = remove_pending_local(data_dir, location).await;
            Err(error)
        }
    }
}

async fn write_body(
    body: Body,
    file: &mut tokio::fs::File,
    limit: u64,
) -> Result<(u64, String), Response> {
    let mut body = body.into_data_stream();
    let mut hasher = Sha256::new();
    let mut size = 0;
    while let Some(bytes) = body
        .try_next()
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "could not read cache upload"))?
    {
        size += bytes.len() as u64;
        if size > limit {
            return Err(too_large(limit));
        }
        hasher.update(&bytes);
        file.write_all(&bytes).await.map_err(|_| unavailable())?;
    }
    file.flush().await.map_err(|_| unavailable())?;
    Ok((size, hex::encode(hasher.finalize())))
}

pub(super) fn new_key(repo_id: i64) -> Result<String, Response> {
    let mut entropy = [0_u8; 32];
    getrandom::fill(&mut entropy).map_err(|_| unavailable())?;
    Ok(format!(
        "ci-cache/{repo_id}/cache-{}.blob",
        hex::encode(entropy)
    ))
}

pub(super) fn location(s3: Option<&S3>, key: &str) -> String {
    if s3.is_some() {
        format!("s3:{key}")
    } else {
        key.to_owned()
    }
}

/// The caller has confirmed metadata publication never took place. If an
/// unlink fails, the durable staging row can still recover the file later.
pub(super) async fn discard_local(data_dir: &Path, s3: Option<&S3>, key: &str) {
    if s3.is_none() {
        let _ = remove_pending_local(data_dir, key).await;
    }
}

pub(super) async fn publish_remote(
    s3: Option<&S3>,
    key: &str,
    staged: Option<&Path>,
    size: u64,
) -> bool {
    match (s3, staged) {
        (Some(s3), Some(staged)) => s3.put_if_absent(key, staged, size).await.ok() == Some(true),
        (None, None) => true,
        _ => false,
    }
}

pub(super) async fn open(
    data_dir: &Path,
    s3: Option<&S3>,
    repo_id: i64,
    entry: &CiCacheEntry,
) -> Result<OpenedObject, Response> {
    let key = ci_cache_blob_key(repo_id, &entry.location)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "cache blob unavailable"))?;
    let object = open_recorded(s3, &entry.location, key, data_dir, key)
        .await
        .map_err(|_| unavailable())?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "cache blob missing"))?;
    if u64::try_from(entry.size).ok() != Some(object.len) {
        return Err(api_error(StatusCode::NOT_FOUND, "cache blob size mismatch"));
    }
    Ok(object)
}

pub(super) fn download(object: OpenedObject, sha256: String) -> Result<Response, Response> {
    let digest = HeaderValue::try_from(sha256).map_err(|_| unavailable())?;
    let mut response = Response::new(Body::from_stream(super::local_download::reader_stream(
        object.reader,
        object.len,
    )));
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/octet-stream"),
    );
    headers.insert(header::CONTENT_LENGTH, HeaderValue::from(object.len));
    headers.insert("x-cache-sha256", digest);
    Ok(private_response(response))
}

pub(super) fn created(entry: CiCacheEntry) -> Response {
    private_response(
        (
            StatusCode::CREATED,
            Json(json!({ "id": entry.id, "size": entry.size, "sha256": entry.sha256 })),
        )
            .into_response(),
    )
}

fn too_large(limit: u64) -> Response {
    private_response(
        (
            StatusCode::PAYLOAD_TOO_LARGE,
            Json(json!({ "error": format!("cache blob exceeded {limit} bytes") })),
        )
            .into_response(),
    )
}

pub(super) fn unavailable() -> Response {
    api_error(StatusCode::SERVICE_UNAVAILABLE, "cache storage unavailable")
}
