use std::{collections::BTreeMap, io};

use axum::{
    Json,
    body::{Body, to_bytes},
    extract::Request,
    http::{Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_objectstore::OpenedObject;
use forged_store::{Identity, LfsObject, ReadableRepository, lfs_object_key};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::io::AsyncReadExt;
use tokio_util::io::ReaderStream;
use url::{Host, Url};

use super::{
    lfs_upload::require_upload,
    public_urls::{http_url, repository_url, request_base},
    repository::RepositoryState,
};
use crate::object_storage::{lfs_local_root, open_recorded};

const MAX_BATCH_BYTES: usize = 1024 * 1024;
const LFS_JSON: &str = "application/vnd.git-lfs+json";

#[derive(Deserialize)]
struct BatchRequest {
    #[serde(default)]
    operation: String,
    objects: Option<Vec<ObjectRequest>>,
}

#[derive(Deserialize)]
struct ObjectRequest {
    #[serde(default)]
    oid: String,
    #[serde(default)]
    size: i64,
}

#[derive(Serialize)]
struct BatchResponse<'a> {
    transfer: &'static str,
    objects: Vec<ObjectResponse<'a>>,
}

#[derive(Serialize)]
struct ObjectResponse<'a> {
    oid: String,
    size: i64,
    #[serde(flatten)]
    result: Option<ObjectResult<'a>>,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum ObjectResult<'a> {
    Actions(BTreeMap<&'static str, TransferAction<'a>>),
    Error { code: u16, message: &'static str },
}

#[derive(Serialize)]
struct TransferAction<'a> {
    href: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    header: Option<Authorization<'a>>,
}

#[derive(Serialize)]
struct Authorization<'a> {
    #[serde(rename = "Authorization")]
    value: &'a str,
}

pub(super) async fn batch(
    state: &RepositoryState,
    repo: &ReadableRepository,
    actor: Option<&Identity>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let bytes = match tokio::time::timeout(
        std::time::Duration::from_secs(60),
        to_bytes(body, MAX_BATCH_BYTES),
    )
    .await
    {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(_)) => return super::git_error(StatusCode::BAD_REQUEST, "invalid json"),
        Err(_) => return super::git_error(StatusCode::REQUEST_TIMEOUT, "LFS request timed out"),
    };
    let Ok(batch) = serde_json::from_slice::<BatchRequest>(&bytes) else {
        return super::git_error(StatusCode::BAD_REQUEST, "invalid json");
    };
    let is_upload = batch.operation == "upload";
    if is_upload {
        if let Err(response) = require_upload(state, repo, actor).await {
            return response;
        }
    }

    let objects = batch.objects.unwrap_or_default();
    let mut oids: Vec<_> = objects
        .iter()
        .filter(|object| lfs_object_key(repo.id, &object.oid).is_some() && object.size >= 0)
        .map(|object| object.oid.as_str())
        .collect();
    oids.sort_unstable();
    oids.dedup();
    let stored = if is_upload || batch.operation == "download" {
        state.store.lfs_objects(repo.id, &oids).await.ok()
    } else {
        None
    };
    let configured_base = http_url(&state.public_url);
    let configured_origin = configured_base.is_some();
    let base = configured_base.or_else(|| request_base(&parts.uri, &parts.headers));
    let trusted_origin = configured_origin
        || base.as_ref().is_some_and(|url| {
            // A reverse proxy can terminate TLS even though its request to
            // Forge arrives over HTTP. Do not send credentials back over that
            // inferred plaintext route unless the client is on loopback.
            url.scheme() == "https" || is_loopback(url)
        });
    let auth = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok());

    let objects = objects
        .into_iter()
        .map(|object| {
            let canonical = lfs_object_key(repo.id, &object.oid);
            let result = if canonical.is_none() {
                object_error(422, "invalid oid")
            } else if object.size < 0 {
                object_error(422, "invalid size")
            } else if !is_upload && batch.operation != "download" {
                object_error(400, "unknown operation")
            } else if let Some(stored) = &stored {
                let metadata = stored.get(&object.oid);
                match metadata {
                    None if !is_upload => object_error(404, "object not found"),
                    Some(metadata)
                        if !available(metadata, canonical.as_deref(), state.s3.is_some()) =>
                    {
                        object_error(503, "object storage unavailable")
                    }
                    Some(metadata) if is_upload && metadata.size == object.size => None,
                    Some(metadata) if !is_upload && metadata.size != object.size => {
                        object_error(422, "object size mismatch")
                    }
                    _ => match &base {
                        Some(_) if auth.is_some() && !trusted_origin => object_error(
                            503,
                            "configure FORGED_PUBLIC_URL for authenticated LFS transfers",
                        ),
                        Some(base) => Some(ObjectResult::Actions(BTreeMap::from([(
                            if is_upload { "upload" } else { "download" },
                            TransferAction {
                                href: download_url(base.clone(), repo, &object.oid).into(),
                                header: auth.map(|value| Authorization { value }),
                            },
                        )]))),
                        None => object_error(503, "object transfer URL unavailable"),
                    },
                }
            } else {
                object_error(503, "object storage unavailable")
            };
            ObjectResponse {
                oid: object.oid,
                size: object.size,
                result,
            }
        })
        .collect();
    (
        [
            (header::CONTENT_TYPE, LFS_JSON),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        Json(BatchResponse {
            transfer: "basic",
            objects,
        }),
    )
        .into_response()
}

fn object_error(code: u16, message: &'static str) -> Option<ObjectResult<'static>> {
    Some(ObjectResult::Error { code, message })
}

fn available(object: &LfsObject, canonical: Option<&str>, s3_available: bool) -> bool {
    object.size >= 0
        && object
            .location
            .strip_prefix("s3:")
            .is_none_or(|key| s3_available && canonical == Some(key))
}

pub(super) async fn download(
    state: &RepositoryState,
    repo: &ReadableRepository,
    oid: &str,
    method: &Method,
) -> Response {
    let Some(key) = lfs_object_key(repo.id, oid) else {
        return super::git_error(StatusCode::BAD_REQUEST, "invalid oid");
    };
    let object = match state.store.lfs_object(repo.id, oid).await {
        Ok(Some(object)) => object,
        Ok(None) => return super::git_error(StatusCode::NOT_FOUND, "object not found"),
        Err(_) => return storage_unavailable(),
    };
    let OpenedObject { reader, len: size } = match open_object(state, &object, &key).await {
        Ok(Some(object)) => object,
        Ok(None) => {
            return super::git_error(StatusCode::NOT_FOUND, "LFS object not found");
        }
        Err(error) => {
            eprintln!("LFS object could not be opened: {error:#}");
            return storage_unavailable();
        }
    };
    if u64::try_from(object.size) != Ok(size) {
        return super::git_error(
            StatusCode::INTERNAL_SERVER_ERROR,
            "LFS object size mismatch",
        );
    }
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        let stream = ReaderStream::new(reader.take(size));
        let mut consumed = 0;
        let mut touch = state.uploads.as_ref().map(|uploads| {
            (
                uploads.clone(),
                state.store.clone(),
                repo.id,
                oid.to_owned(),
            )
        });
        if size == 0 {
            mark_download(touch.take());
        }
        Body::from_stream(stream.map(move |result| {
            if let Ok(bytes) = &result {
                consumed += bytes.len() as u64;
                if consumed == size {
                    mark_download(touch.take());
                }
            }
            result
        }))
    };
    (
        [
            (header::CONTENT_TYPE, "application/octet-stream".to_owned()),
            (header::CONTENT_LENGTH, size.to_string()),
            (header::ETAG, format!("\"{oid}\"")),
            (
                header::CACHE_CONTROL,
                "private, max-age=31536000, immutable".to_owned(),
            ),
        ],
        body,
    )
        .into_response()
}

async fn open_object(
    state: &RepositoryState,
    object: &LfsObject,
    canonical: &str,
) -> anyhow::Result<Option<OpenedObject>> {
    let local_key = canonical
        .strip_prefix("lfs/")
        .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
    open_recorded(
        state.s3.as_ref(),
        &object.location,
        canonical,
        &lfs_local_root(&state.data_dir),
        local_key,
    )
    .await
}

fn mark_download(
    parameters: Option<(
        tokio_util::task::TaskTracker,
        forged_store::Store,
        i64,
        String,
    )>,
) {
    if let Some((uploads, store, repo_id, oid)) = parameters {
        uploads.spawn(async move {
            if let Err(error) = store.touch_lfs_download(repo_id, &oid).await {
                eprintln!("could not record LFS download: {error:#}");
            }
        });
    }
}

pub(super) fn storage_unavailable() -> Response {
    super::git_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "object storage unavailable",
    )
}

fn is_loopback(url: &Url) -> bool {
    match url.host() {
        Some(Host::Domain("localhost" | "localhost.")) => true,
        Some(Host::Ipv4(address)) => address.is_loopback(),
        Some(Host::Ipv6(address)) => address.is_loopback(),
        _ => false,
    }
}

fn download_url(base: Url, repo: &ReadableRepository, oid: &str) -> Url {
    let mut url = repository_url(base, repo);
    url.path_segments_mut()
        .expect("validated HTTP URL has hierarchical path")
        .extend(["info", "lfs", "objects", oid]);
    url
}
