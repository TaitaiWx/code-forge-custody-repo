use std::{
    path::{Path as FsPath, PathBuf},
    time::Duration,
};

use axum::{
    Json,
    body::Body,
    extract::{Path, Request, State},
    http::{HeaderMap, Method, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_objectstore::S3;
use forged_store::{
    MAX_RUNNER_ARTIFACT_BYTES, RunnerArtifactDownload, RunnerArtifactError,
    RunnerArtifactReservation, Store, valid_runner_artifact_name,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use tempfile::TempPath;
use tokio::{io::AsyncWriteExt, time::timeout};
use tokio_util::sync::CancellationToken;

use super::{RunnerService, api_error, private_response, store_unavailable};
use crate::{
    http::payloads::send_artifact,
    object_storage::{publish_pending_local, remove_pending_local},
};

const CLEANUP_POLL: Duration = Duration::from_secs(15);
const CLEANUP_PASS_LIMIT: Duration = Duration::from_secs(90);
const CLEANUP_OBJECT_LIMIT: Duration = Duration::from_secs(15);
const CLEANUP_CONCURRENCY: usize = 8;
const CLEANUP_RETRY: SignedDuration = SignedDuration::from_mins(5);

pub(crate) async fn recover_runner_artifacts(
    store: Store,
    data_dir: PathBuf,
    s3: Option<S3>,
    shutdown: CancellationToken,
) {
    let artifacts = data_dir.join("artifacts");
    let mut tick = tokio::time::interval(CLEANUP_POLL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            _ = tick.tick() => (),
        }
        let pass = timeout(CLEANUP_PASS_LIMIT, sweep(&store, &artifacts, s3.as_ref()));
        let result = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            result = pass => result,
        };
        match result {
            Ok(Ok(())) => (),
            Ok(Err(error)) => eprintln!("runner artifact cleanup: {error:#}"),
            Err(_) => eprintln!("runner artifact cleanup reached its time limit"),
        }
    }
}

async fn sweep(store: &Store, artifacts: &FsPath, s3: Option<&S3>) -> anyhow::Result<()> {
    loop {
        let due = store
            .claim_runner_artifact_cleanup(Timestamp::now())
            .await?;
        if due.is_empty() {
            return Ok(());
        }
        stream::iter(due.into_iter().map(|cleanup| async move {
            let done = match store.runner_artifact_in_use(&cleanup).await {
                Ok(true) => true,
                Ok(false) => {
                    if let Some((remote, key)) = cleanup.object() {
                        match timeout(
                            CLEANUP_OBJECT_LIMIT,
                            delete_object(artifacts, s3, remote, key),
                        )
                        .await
                        {
                            Ok(Ok(())) => true,
                            Ok(Err(error)) => {
                                eprintln!("could not remove pending runner artifact: {error:#}");
                                false
                            }
                            Err(_) => {
                                eprintln!("pending runner artifact removal timed out");
                                false
                            }
                        }
                    } else {
                        false
                    }
                }
                Err(error) => {
                    eprintln!("could not verify pending runner artifact: {error:#}");
                    false
                }
            };
            let retry = (!done).then(|| Timestamp::now() + CLEANUP_RETRY);
            store.finish_runner_artifact_cleanup(&cleanup, retry).await
        }))
        .buffer_unordered(CLEANUP_CONCURRENCY)
        .try_collect::<Vec<_>>()
        .await?;
    }
}

async fn delete_object(
    artifacts: &FsPath,
    s3: Option<&S3>,
    remote: bool,
    key: &str,
) -> anyhow::Result<()> {
    if remote {
        s3.ok_or_else(|| anyhow::anyhow!("S3 is not configured"))?
            .delete(key)
            .await
    } else {
        Ok(remove_pending_local(artifacts, key).await?)
    }
}

pub(super) async fn upload(
    State(state): State<RunnerService>,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let (job_id, token) = active_job(&state, request.headers()).await?;
    let token = token.to_owned();
    state.allow_mutation().await?;
    if !valid_runner_artifact_name(&name) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid name"));
    }
    if request
        .headers()
        .get(header::CONTENT_LENGTH)
        .and_then(|length| length.to_str().ok()?.parse::<u64>().ok())
        .is_some_and(|length| length > MAX_RUNNER_ARTIFACT_BYTES)
    {
        return Err(too_large());
    }
    let staged = timeout(Duration::from_secs(60), stage(request.into_body()))
        .await
        .map_err(|_| api_error(StatusCode::REQUEST_TIMEOUT, "artifact upload timed out"))??;
    // Keep bytes, quota reservation and metadata together after client
    // cancellation. The serving supervisor drains publication tasks on shutdown.
    let uploads = state.uploads.clone();
    uploads
        .spawn(publish(state, job_id, token, name, staged))
        .await
        .map_err(|error| {
            eprintln!("runner artifact publication task failed: {error}");
            storage_unavailable()
        })?
}

pub(super) async fn download(
    State(state): State<RunnerService>,
    Path(name): Path<String>,
    headers: HeaderMap,
    method: Method,
) -> Result<Response, Response> {
    let (job_id, token) = active_job(&state, &headers).await?;
    match state
        .store
        .runner_artifact_by_name(job_id, token, &name)
        .await
        .map_err(store_unavailable)?
    {
        RunnerArtifactDownload::Found(artifact) => {
            let response = send_artifact(
                state.s3.as_ref(),
                &state.data_dir.join("artifacts"),
                artifact,
                method,
            )
            .await;
            if state
                .store
                .active_runner_job_for_token(token)
                .await
                .map_err(store_unavailable)?
                != Some(job_id)
            {
                return Err(job_gone());
            }
            Ok(response)
        }
        RunnerArtifactDownload::Missing => {
            Err(api_error(StatusCode::NOT_FOUND, "artifact not found"))
        }
        RunnerArtifactDownload::LeaseLost => Err(job_gone()),
    }
}

pub(super) async fn active_job<'a>(
    state: &RunnerService,
    headers: &'a HeaderMap,
) -> Result<(i64, &'a str), Response> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "job token required"))?;
    if !token.starts_with("forged_job_") || token.len() > 256 {
        return Err(api_error(StatusCode::UNAUTHORIZED, "invalid job token"));
    }
    let job_id = state
        .store
        .active_runner_job_for_token(token)
        .await
        .map_err(store_unavailable)?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "invalid job token"))?;
    Ok((job_id, token))
}

struct StagedArtifact {
    digest: String,
    path: TempPath,
    size: u64,
}

async fn stage(body: Body) -> Result<StagedArtifact, Response> {
    let file = tokio::task::spawn_blocking(tempfile::NamedTempFile::new)
        .await
        .map_err(stage_error)?
        .map_err(stage_error)?;
    let (file, path) = file.into_parts();
    let mut file = tokio::fs::File::from_std(file);
    let mut body = body.into_data_stream();
    let mut digest = Sha256::new();
    let mut size = 0_u64;
    while let Some(bytes) = body
        .try_next()
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "could not read artifact upload"))?
    {
        size = size.saturating_add(bytes.len() as u64);
        if size > MAX_RUNNER_ARTIFACT_BYTES {
            return Err(too_large());
        }
        digest.update(&bytes);
        file.write_all(&bytes).await.map_err(stage_error)?;
    }
    file.flush().await.map_err(stage_error)?;
    Ok(StagedArtifact {
        path,
        size,
        digest: hex::encode(digest.finalize()),
    })
}

async fn publish(
    state: RunnerService,
    job_id: i64,
    token: String,
    name: String,
    staged: StagedArtifact,
) -> Result<Response, Response> {
    let remote = state.s3.is_some();
    let reservation = state
        .store
        .reserve_runner_artifact(job_id, &token, &name, staged.size, remote)
        .await
        .map_err(reservation_error)?;
    if reservation.remaining().is_zero() {
        abandon(&state, &reservation, true).await;
        return Err(reservation_error(RunnerArtifactError::ReservationExpired));
    }
    let published = if let Some(s3) = &state.s3 {
        match timeout(
            reservation.remaining(),
            s3.put_if_absent(reservation.key(), staged.path.as_ref(), staged.size),
        )
        .await
        {
            Ok(result) => result,
            Err(error) => Err(error.into()),
        }
    } else {
        publish_pending_local(
            &state.data_dir.join("artifacts"),
            reservation.key(),
            staged.path.as_ref(),
            reservation.expires_at(),
        )
        .await
        .map_err(Into::into)
    };
    match published {
        Ok(true) => (),
        Ok(false) => {
            abandon(&state, &reservation, false).await;
            eprintln!("runner artifact storage key already exists");
            return Err(storage_unavailable());
        }
        Err(error) => {
            eprintln!("could not publish runner artifact bytes: {error:#}");
            // An S3 error can arrive while the service is still settling a
            // request, so use the original expiry and cleanup grace period.
            abandon(&state, &reservation, !remote).await;
            return Err(storage_unavailable());
        }
    }

    let id = match state
        .store
        .finalize_runner_artifact(&reservation, &token, &staged.digest)
        .await
    {
        Ok(id) => id,
        Err(RunnerArtifactError::CommitUncertain(error)) => {
            eprintln!("could not confirm runner artifact commit: {error:#}");
            match state.store.recover_runner_artifact(&reservation).await {
                Ok(Some(id)) => id,
                Ok(None) => {
                    abandon(&state, &reservation, true).await;
                    return Err(storage_unavailable());
                }
                Err(error) => {
                    // Bytes may already be referenced by committed metadata.
                    eprintln!("could not resolve runner artifact commit: {error:#}");
                    return Err(storage_unavailable());
                }
            }
        }
        Err(error) => {
            abandon(&state, &reservation, true).await;
            return Err(reservation_error(error));
        }
    };
    Ok(private_response(
        (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "id": id, "size": staged.size,
            })),
        )
            .into_response(),
    ))
}

async fn abandon(
    state: &RunnerService,
    reservation: &RunnerArtifactReservation,
    publication_finished: bool,
) {
    if let Err(error) = state
        .store
        .abandon_runner_artifact(reservation, publication_finished)
        .await
    {
        eprintln!("could not release runner artifact reservation: {error:#}");
    }
}

fn too_large() -> Response {
    api_error(StatusCode::PAYLOAD_TOO_LARGE, "artifact exceeds 512 MiB")
}

fn job_gone() -> Response {
    api_error(StatusCode::GONE, "job is not in the required state")
}

fn storage_unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "artifact storage unavailable",
    )
}

fn stage_error(error: impl std::fmt::Display) -> Response {
    eprintln!("could not stage runner artifact: {error}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "could not write artifact",
    )
}

fn reservation_error(error: RunnerArtifactError) -> Response {
    match error {
        RunnerArtifactError::LeaseLost => job_gone(),
        RunnerArtifactError::InvalidArtifact => {
            api_error(StatusCode::BAD_REQUEST, "invalid artifact")
        }
        RunnerArtifactError::Maintenance => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        RunnerArtifactError::QuotaExceeded => {
            api_error(StatusCode::INSUFFICIENT_STORAGE, "storage quota exceeded")
        }
        RunnerArtifactError::ReservationExpired => api_error(
            StatusCode::CONFLICT,
            "upload reservation expired; retry the upload",
        ),
        RunnerArtifactError::Database(error) => {
            eprintln!("could not commit runner artifact: {error:#}");
            storage_unavailable()
        }
        RunnerArtifactError::CommitUncertain(error) => {
            eprintln!("could not confirm runner artifact commit: {error:#}");
            storage_unavailable()
        }
    }
}
