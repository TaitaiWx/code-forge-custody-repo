use std::path::Path as FilePath;

use axum::{
    Json, Router,
    body::Body,
    extract::{Path, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use chrono::DateTime;
use forged_objectstore::{OpenedObject, S3};
use forged_store::ArtifactDownload;
use futures_util::StreamExt;
use percent_encoding::{NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Serialize;
use tokio_util::task::TaskTracker;

use super::{api_error, private_response, repository::RepositoryState};
use crate::object_storage::open_recorded;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/ci/artifacts/download/{id}", get(artifact_download))
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/artifacts",
            get(list_artifacts),
        )
}

pub(super) async fn release_asset<const VERIFY: bool>(
    State(state): State<RepositoryState>,
    Path((owner, name, tag, filename)): Path<(String, String, String, String)>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    let repo = match state.authorize(&headers, &owner, &name, false).await {
        Ok((repo, _)) => repo,
        Err(response) => {
            return match response.status() {
                StatusCode::FORBIDDEN | StatusCode::UNAUTHORIZED => {
                    release_error(StatusCode::FORBIDDEN, "forbidden")
                }
                StatusCode::NOT_FOUND => release_error(StatusCode::NOT_FOUND, "repo not found"),
                _ => response,
            };
        }
    };
    static DIGEST_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);
    let _permit = if VERIFY {
        if !repo.can_admin {
            return api_error(StatusCode::FORBIDDEN, "repository administrator required");
        }
        let Ok(permit) = DIGEST_READS.try_acquire() else {
            return api_error(StatusCode::TOO_MANY_REQUESTS, "asset verification busy");
        };
        Some(permit)
    } else {
        None
    };
    let asset = match state.store.release_asset(repo.id, &tag, &filename).await {
        Ok(Some(asset)) => asset,
        Ok(None) => return release_error(StatusCode::NOT_FOUND, "release not found"),
        Err(error) => {
            eprintln!("could not load release asset metadata: {error:#}");
            return release_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "release storage unavailable",
            );
        }
    };
    let Some(id) = asset.id else {
        return release_error(StatusCode::NOT_FOUND, "asset not found");
    };
    let object = match open_payload(
        state.s3.as_ref(),
        &state.data_dir.join("release-assets"),
        &asset.location,
        asset.keys(),
        asset.size,
    )
    .await
    {
        Ok(object) => object,
        Err(PayloadError::Location) => {
            return release_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid release asset location",
            );
        }
        Err(PayloadError::Missing) => {
            return release_error(StatusCode::NOT_FOUND, "asset not found");
        }
        Err(PayloadError::Size) => {
            return release_error(StatusCode::INTERNAL_SERVER_ERROR, "asset size mismatch");
        }
        Err(PayloadError::Storage(error)) => {
            eprintln!("could not open release asset {id}: {error:#}");
            return release_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "release storage unavailable",
            );
        }
    };
    if VERIFY {
        use sha2::{Digest, Sha256};
        let mut stream = super::local_download::reader_stream(object.reader, object.len);
        let mut digest = Sha256::new();
        let mut size = 0;
        while let Some(chunk) = stream.next().await {
            let Ok(bytes) = chunk else {
                return api_error(StatusCode::SERVICE_UNAVAILABLE, "asset read failed");
            };
            size += bytes.len() as u64;
            digest.update(bytes);
        }
        if size != object.len {
            return api_error(StatusCode::INTERNAL_SERVER_ERROR, "incomplete asset");
        }
        return private_response(
            Json(serde_json::json!({
                "size": size, "sha256": format!("{:x}", digest.finalize())
            }))
            .into_response(),
        );
    }
    let content_type = HeaderValue::from_str(&asset.content_type)
        .ok()
        .filter(|value| !value.is_empty())
        .unwrap_or_else(binary_content_type);
    let counter = state.uploads.map(|tasks| ReleaseDownload {
        tasks,
        store: state.store,
        id,
    });
    payload_response(object, method, &asset.name, content_type, counter)
}

async fn artifact_download(
    State(state): State<RepositoryState>,
    Path(id): Path<String>,
    headers: HeaderMap,
    method: Method,
) -> Response {
    let Ok(id) = id.parse::<i64>() else {
        return api_error(StatusCode::BAD_REQUEST, "invalid id");
    };
    let actor = match state.authentication.identify(&headers, false).await {
        Ok(actor) => actor.map(|actor| actor.id),
        Err(error) => return error.into_response(),
    };
    let artifact = match state.store.artifact_download(id, actor).await {
        Ok(Some(artifact)) if artifact.can_read => artifact,
        Ok(Some(_)) => return api_error(StatusCode::FORBIDDEN, "forbidden"),
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "not found"),
        Err(error) => {
            eprintln!("could not load artifact {id}: {error:#}");
            return api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "artifact storage unavailable",
            );
        }
    };
    send_artifact(
        state.s3.as_ref(),
        &state.data_dir.join("artifacts"),
        artifact,
        method,
    )
    .await
}

pub(super) async fn send_artifact(
    s3: Option<&S3>,
    root: &FilePath,
    artifact: ArtifactDownload,
    method: Method,
) -> Response {
    let object =
        match open_payload(s3, root, &artifact.location, artifact.keys(), artifact.size).await {
            Ok(object) => object,
            Err(PayloadError::Location) => {
                return api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "invalid artifact location",
                );
            }
            Err(PayloadError::Missing) => {
                return api_error(StatusCode::NOT_FOUND, "artifact not found");
            }
            Err(PayloadError::Size) => {
                return api_error(StatusCode::INTERNAL_SERVER_ERROR, "artifact size mismatch");
            }
            Err(PayloadError::Storage(error)) => {
                eprintln!("could not open artifact {}: {error:#}", artifact.id);
                return api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "artifact storage unavailable",
                );
            }
        };
    payload_response(object, method, &artifact.name, binary_content_type(), None)
}

async fn list_artifacts(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Response {
    let actor = match state.authentication.identify(&headers, false).await {
        Ok(Some(actor)) => actor,
        Ok(None) => return api_error(StatusCode::UNAUTHORIZED, "unauthorized"),
        Err(error) => return error.into_response(),
    };
    let repo = match state.lookup(&owner, &name, Some(actor.id), false).await {
        Ok(repo) => repo,
        Err(response) => return response,
    };
    let id = match id.parse::<i64>() {
        Ok(id) if id > 0 => id,
        _ => return api_error(StatusCode::BAD_REQUEST, "invalid pipeline id"),
    };
    let rows = match state.store.pipeline_artifacts(repo.id, id).await {
        Ok(Some(artifacts)) => artifacts,
        Ok(None) => return api_error(StatusCode::NOT_FOUND, "pipeline not found"),
        Err(error) => {
            eprintln!("could not list pipeline artifacts: {error:#}");
            return api_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load pipeline artifacts",
            );
        }
    };
    let artifacts: Vec<_> = rows
        .into_iter()
        .map(|artifact| ArtifactDto {
            id: artifact.id,
            name: artifact.name,
            size: artifact.size,
            job_id: artifact.job_id,
            created_at: DateTime::parse_from_rfc3339(&artifact.created_at)
                .map(|timestamp| timestamp.format("%Y-%m-%dT%H:%M:%SZ").to_string())
                .unwrap_or_else(|_| "0001-01-01T00:00:00Z".to_owned()),
            url: format!("/api/ci/artifacts/download/{}", artifact.id),
        })
        .collect();
    private_response(Json(artifacts).into_response())
}

#[derive(Serialize)]
struct ArtifactDto {
    id: i64,
    name: String,
    size: i64,
    job_id: i64,
    created_at: String,
    url: String,
}

enum PayloadError {
    Location,
    Missing,
    Size,
    Storage(anyhow::Error),
}

async fn open_payload(
    s3: Option<&S3>,
    root: &FilePath,
    location: &str,
    keys: Option<(String, String)>,
    size: i64,
) -> Result<OpenedObject, PayloadError> {
    let (local, remote) = keys.ok_or(PayloadError::Location)?;
    let object = open_recorded(s3, location, &remote, root, &local)
        .await
        .map_err(PayloadError::Storage)?
        .ok_or(PayloadError::Missing)?;
    if u64::try_from(size) != Ok(object.len) {
        return Err(PayloadError::Size);
    }
    Ok(object)
}

fn binary_content_type() -> HeaderValue {
    HeaderValue::from_static("application/octet-stream")
}

fn release_error(status: StatusCode, message: &'static str) -> Response {
    private_response((status, format!("{message}\n")).into_response())
}

struct ReleaseDownload {
    tasks: TaskTracker,
    store: forged_store::Store,
    id: i64,
}

impl ReleaseDownload {
    fn record(self) {
        self.tasks.spawn(async move {
            if let Err(error) = self.store.count_release_asset_download(self.id).await {
                eprintln!("could not record release asset download: {error:#}");
            }
        });
    }
}

fn payload_response(
    OpenedObject { reader, len }: OpenedObject,
    method: Method,
    filename: &str,
    content_type: HeaderValue,
    mut counter: Option<ReleaseDownload>,
) -> Response {
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        if len == 0
            && let Some(counter) = counter.take()
        {
            counter.record();
        }
        let mut consumed = 0;
        Body::from_stream(
            super::local_download::reader_stream(reader, len).map(move |result| {
                if let Ok(bytes) = &result {
                    consumed += bytes.len() as u64;
                    if consumed == len
                        && let Some(counter) = counter.take()
                    {
                        counter.record();
                    }
                }
                result
            }),
        )
    };
    private_response(
        (
            [
                (header::CONTENT_TYPE, content_type),
                (header::CONTENT_LENGTH, HeaderValue::from(len)),
                (header::CONTENT_DISPOSITION, attachment(filename)),
            ],
            body,
        )
            .into_response(),
    )
}

pub(super) fn attachment(filename: &str) -> HeaderValue {
    let sanitized: String = filename
        .chars()
        .map(|character| {
            if character.is_control() || matches!(character, '/' | '\\') {
                '_'
            } else {
                character
            }
        })
        .collect();
    if sanitized.is_empty() {
        return HeaderValue::from_static("attachment");
    }
    let value = if !sanitized.is_ascii() {
        let encoded = utf8_percent_encode(&sanitized, NON_ALPHANUMERIC);
        format!("attachment; filename*=UTF-8''{encoded}")
    } else if sanitized
        .bytes()
        .all(|byte| byte.is_ascii_graphic() && !b"()<>@,;:\\\"/[]?=".contains(&byte))
    {
        format!("attachment; filename={sanitized}")
    } else {
        format!(
            "attachment; filename=\"{}\"",
            sanitized.replace('"', "\\\"")
        )
    };
    HeaderValue::from_str(&value).unwrap_or_else(|_| HeaderValue::from_static("attachment"))
}
