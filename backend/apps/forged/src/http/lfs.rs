use std::{io, time::Duration};

use axum::{
    Json,
    body::{Body, to_bytes},
    extract::Request,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_objectstore::{ObjectRange, OpenedObject};
use forged_store::{Identity, LfsObject, ReadableRepository, lfs_object_key};
use futures_util::StreamExt;
use serde::{Deserialize, Serialize};
use tokio::sync::mpsc;
use url::{Host, Url};

use super::{
    lfs_upload::{MAX_UPLOAD_BYTES, require_upload},
    local_download,
    public_urls::{http_url, repository_url, request_base},
    repository::RepositoryState,
};
use crate::object_storage::{lfs_local_root, open_recorded_range};

const MAX_BATCH_BYTES: usize = 1024 * 1024;
const LFS_JSON: &str = "application/vnd.git-lfs+json";

#[derive(Deserialize)]
struct BatchRequest {
    #[serde(default)]
    operation: String,
    #[serde(default)]
    transfers: Option<Vec<String>>,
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
    Actions(Transfer<'a>),
    Error { code: u16, message: &'static str },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Transfer<'a> {
    Upload(TransferAction<'a>),
    Download(TransferAction<'a>),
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
    if is_upload && let Err(response) = require_upload(state, repo, actor).await {
        return response;
    }

    let tus = is_upload
        && !batch
            .objects
            .iter()
            .flatten()
            .any(|object| object.size == 0)
        && batch
            .transfers
            .as_ref()
            .is_some_and(|names| names.iter().any(|v| v == "tus"));
    if !tus
        && batch
            .transfers
            .as_ref()
            .is_some_and(|names| !names.is_empty() && !names.iter().any(|v| v == "basic"))
    {
        return super::git_error(StatusCode::NOT_ACCEPTABLE, "unsupported LFS transfer");
    }
    let mut objects = batch.objects.unwrap_or_default();
    for object in &mut objects {
        object.oid.make_ascii_lowercase();
    }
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
    let base = base.map(|url| object_base(url, repo));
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
            } else if is_upload && object.size as u64 > MAX_UPLOAD_BYTES {
                object_error(413, "LFS object exceeds 5 GiB")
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
                        Some(base) => {
                            let action = TransferAction {
                                href: if tus {
                                    format!("{base}/{}/tus/{}", object.oid, object.size)
                                } else {
                                    format!("{base}/{}", object.oid)
                                },
                                header: auth.map(|value| Authorization { value }),
                            };
                            Some(ObjectResult::Actions(if is_upload {
                                Transfer::Upload(action)
                            } else {
                                Transfer::Download(action)
                            }))
                        }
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
            transfer: if tus { "tus" } else { "basic" },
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
    headers: &HeaderMap,
) -> Response {
    Reader {
        store: &state.store,
        data_dir: &state.data_dir,
        s3: state.s3.as_ref(),
        touch: state.lfs_downloads.clone(),
    }
    .download(repo.id, oid, method, headers)
    .await
}

pub(super) struct Reader<'a> {
    pub store: &'a forged_store::Store,
    pub data_dir: &'a std::path::Path,
    pub s3: Option<&'a forged_objectstore::S3>,
    pub touch: Option<mpsc::Sender<i64>>,
}

impl Reader<'_> {
    pub(super) async fn download(
        &self,
        repo: i64,
        oid: &str,
        method: &Method,
        headers: &HeaderMap,
    ) -> Response {
        let Some(key) = lfs_object_key(repo, oid) else {
            return super::git_error(StatusCode::BAD_REQUEST, "invalid oid");
        };
        let object = match self.store.lfs_object(repo, oid).await {
            Ok(Some(object)) => object,
            Ok(None) => return super::git_error(StatusCode::NOT_FOUND, "object not found"),
            Err(_) => return storage_unavailable(),
        };
        let Ok(total) = u64::try_from(object.size) else {
            return storage_unavailable();
        };
        let etag = format!("\"{oid}\"");
        let range = match local_download::requested_range(method, headers, total, Some(&etag)) {
            Ok(range) => range,
            Err(response) => return response,
        };
        let OpenedObject { reader, len: size } = match self.open_object(&object, &key, range).await
        {
            Ok(Some(object)) => object,
            Ok(None) => {
                return super::git_error(StatusCode::NOT_FOUND, "LFS object not found");
            }
            Err(error) => {
                eprintln!("LFS object could not be opened: {error:#}");
                return storage_unavailable();
            }
        };
        if range.map_or(total, ObjectRange::content_length) != size {
            return super::git_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "LFS object size mismatch",
            );
        }
        let body = if method == Method::HEAD {
            Body::empty()
        } else {
            let stream = local_download::reader_stream(reader, size);
            let mut consumed = 0;
            let mut touch = self.touch.clone();
            let id = object.id;
            if size == 0 {
                record_download(touch.take(), id).await;
            }
            Body::from_stream(stream.then(move |result| {
                let finished = match &result {
                    Ok(bytes) => {
                        consumed += bytes.len() as u64;
                        if consumed == size { touch.take() } else { None }
                    }
                    Err(_) => {
                        touch.take();
                        None
                    }
                };
                async move {
                    record_download(finished, id).await;
                    result
                }
            }))
        };
        let mut response =
            local_download::download_response(body, "application/octet-stream", total, range);
        response
            .headers_mut()
            .insert(header::ETAG, etag.parse().expect("hexadecimal oid"));
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, max-age=31536000, immutable"),
        );
        response
    }

    async fn open_object(
        &self,
        object: &LfsObject,
        canonical: &str,
        range: Option<ObjectRange>,
    ) -> anyhow::Result<Option<OpenedObject>> {
        let local_key = canonical
            .strip_prefix("lfs/")
            .ok_or_else(|| io::Error::from(io::ErrorKind::InvalidInput))?;
        open_recorded_range(
            self.s3,
            &object.location,
            canonical,
            &lfs_local_root(self.data_dir),
            local_key,
            range,
        )
        .await
    }
}
async fn record_download(queue: Option<mpsc::Sender<i64>>, id: i64) {
    if let Some(queue) = queue
        && queue.send(id).await.is_err()
    {
        eprintln!("LFS download tracking unavailable");
    }
}

pub(super) fn track_downloads(
    store: forged_store::Store,
    tasks: &tokio_util::task::TaskTracker,
) -> mpsc::Sender<i64> {
    let (sender, mut queue) = mpsc::channel(512);
    tasks.spawn(async move {
        let mut ids = Vec::with_capacity(queue.max_capacity());
        loop {
            forged_concurrency::receive_batch(&mut queue, &mut ids, Duration::from_millis(20))
                .await;
            if ids.is_empty() {
                break;
            }
            ids.sort_unstable();
            ids.dedup();
            if let Err(error) = store.touch_lfs_downloads(&ids).await {
                eprintln!("could not record LFS downloads: {error:#}");
            }
        }
    });
    sender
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

fn object_base(base: Url, repo: &ReadableRepository) -> Url {
    let mut url = repository_url(base, repo);
    url.path_segments_mut()
        .expect("validated HTTP URL has hierarchical path")
        .extend(["info", "lfs", "objects"]);
    url
}
