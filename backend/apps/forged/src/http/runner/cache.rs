use std::{path::PathBuf, time::Duration};

use axum::{
    Json,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_objectstore::S3;
use forged_store::{
    CiCacheUpload, CiCacheUploadError, HOST_SHELL_CACHE_PREFIX, Store, WorkflowCacheDeletion,
    WorkflowCacheScope, ci_cache_blob_key,
};
use futures_util::{StreamExt, TryStreamExt, stream};
use jiff::{SignedDuration, Timestamp};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

use super::{RunnerService, api_error, private_response, read_json};
use crate::{http::ci_cache_blob as blob, object_storage::remove_pending_local};

const ENDPOINT: &str = "/api/ci/workflow-cache";
const MAX_BYTES: u64 = 512 << 20;
const SWEEP_INTERVAL: Duration = Duration::from_secs(60 * 60);
const SWEEP_TIMEOUT: Duration = Duration::from_secs(2 * 60);
const DELETE_TIMEOUT: Duration = Duration::from_secs(15);
const DELETE_CONCURRENCY: usize = 8;

#[derive(Deserialize)]
struct Lookup {
    key: String,
    version: String,
    restore_keys: Option<Vec<String>>,
}

pub(crate) async fn recover_workflow_cache(
    store: Store,
    data_dir: PathBuf,
    s3: Option<S3>,
    retention_days: i64,
    shutdown: CancellationToken,
) {
    let retention = if retention_days > 0 {
        retention_days
    } else {
        7
    };
    let retention = retention.checked_mul(86400).map(SignedDuration::from_secs);
    let mut tick = tokio::time::interval(SWEEP_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            _ = tick.tick() => (),
        }
        let sweep = tokio::time::timeout(
            SWEEP_TIMEOUT,
            sweep_cache(&store, &data_dir, s3.as_ref(), retention),
        );
        let result = tokio::select! {
            biased;
            _ = shutdown.cancelled() => return,
            result = sweep => result,
        };
        match result {
            Ok(Ok(())) => (),
            Ok(Err(_)) => eprintln!("could not finish workflow cache housekeeping"),
            Err(_) => eprintln!("workflow cache housekeeping reached its time limit"),
        }
    }
}

async fn sweep_cache(
    store: &Store,
    data_dir: &std::path::Path,
    s3: Option<&S3>,
    retention: Option<SignedDuration>,
) -> anyhow::Result<()> {
    let now = Timestamp::now();
    store.expire_storage_reservations(now).await?;
    let cutoff = retention.and_then(|age| now.checked_sub(age).ok());
    loop {
        let expired = match cutoff {
            Some(cutoff) => store.prune_workflow_cache_entries(cutoff).await?,
            None => 0,
        };
        let due = store
            .claim_workflow_cache_deletions(Timestamp::now())
            .await?;
        if due.is_empty() && expired == 0 {
            return Ok(());
        }
        stream::iter(due.into_iter().map(|deletion| async move {
            let used = store.workflow_cache_blob_in_use(&deletion).await?;
            let retry = if used || delete_blob(data_dir, s3, &deletion).await {
                None
            } else {
                Some(Timestamp::now() + SignedDuration::from_hours(1))
            };
            store.finish_workflow_cache_deletion(&deletion, retry).await
        }))
        .buffer_unordered(DELETE_CONCURRENCY)
        .try_collect::<Vec<()>>()
        .await?;
    }
}

async fn delete_blob(
    data_dir: &std::path::Path,
    s3: Option<&S3>,
    deletion: &WorkflowCacheDeletion,
) -> bool {
    let Some(key) = ci_cache_blob_key(deletion.repo_id, &deletion.location) else {
        return true;
    };
    tokio::time::timeout(DELETE_TIMEOUT, async {
        if deletion.location.starts_with("s3:") {
            match s3 {
                Some(s3) => s3.delete(key).await.is_ok(),
                None => false,
            }
        } else {
            remove_pending_local(data_dir, key).await.is_ok()
        }
    })
    .await
    .unwrap_or(false)
}

pub(super) async fn lookup(
    State(state): State<RunnerService>,
    request: Request,
) -> Result<Response, Response> {
    let token = Zeroizing::new(job_token(request.headers())?.to_owned());
    let query: Lookup = read_json(request, 32 << 10).await?;
    let (job_id, scope) = cache_scope(&state, &token, false).await?;
    let restore_keys = query.restore_keys.unwrap_or_default();
    if !valid_key(&query.key, 512) || !valid_key(&query.version, 128) || restore_keys.len() > 20 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid workflow cache lookup",
        ));
    }
    if restore_keys.iter().any(|key| !valid_key(key, 512)) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid restore key"));
    }

    for reference in [&scope.reference, &scope.fallback] {
        if reference.is_empty() {
            continue;
        }
        let version = cache_version(reference, &query.version, scope.host_shell);
        let options = [(query.key.as_str(), false), (query.key.as_str(), true)]
            .into_iter()
            .chain(restore_keys.iter().map(|key| (key.as_str(), true)));
        for (key, prefix) in options {
            if let Some(entry) = state
                .store
                .lookup_workflow_cache(scope.repo_id, reference, key, &version, prefix)
                .await
                .map_err(|_| unavailable())?
            {
                recheck_cache_access(&state, &token, job_id, &scope).await?;
                return Ok(private_response(
                    Json(json!({
                        "hit": true,
                        "restore_hit": entry.key != query.key,
                        "id": entry.id,
                        "size": entry.size,
                        "sha256": entry.sha256,
                        "download_url": format!("{ENDPOINT}/{}", entry.id),
                    }))
                    .into_response(),
                ));
            }
        }
    }
    recheck_cache_access(&state, &token, job_id, &scope).await?;
    Ok(private_response(
        Json(json!({ "hit": false })).into_response(),
    ))
}

pub(super) async fn download(
    State(state): State<RunnerService>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let token = job_token(&headers)?;
    let (job_id, scope) = cache_scope(&state, token, false).await?;
    let id = id
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid cache ID"))?;
    let entry = state
        .store
        .workflow_cache_entry(&scope, id)
        .await
        .map_err(|_| unavailable())?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "workflow cache not found"))?;
    let object = blob::open(&state.data_dir, state.s3.as_ref(), scope.repo_id, &entry).await?;
    state.store.touch_ci_cache(entry.id).await;
    recheck_cache_access(&state, token, job_id, &scope).await?;
    blob::download(object, entry.sha256)
}

pub(super) async fn upload(
    State(state): State<RunnerService>,
    request: Request,
) -> Result<Response, Response> {
    let token = Zeroizing::new(job_token(request.headers())?.to_owned());
    let (job_id, scope) = cache_scope(&state, &token, true).await?;
    state.allow_mutation().await?;
    if scope.reference.is_empty() || scope.archived {
        return Err(write_forbidden());
    }
    let mut key = None;
    let mut version = None;
    for (field, value) in
        url::form_urlencoded::parse(request.uri().query().unwrap_or_default().as_bytes())
    {
        match field.as_ref() {
            "key" if key.is_none() => key = Some(value.into_owned()),
            "version" if version.is_none() => version = Some(value.into_owned()),
            _ => (),
        }
    }
    let key = key.filter(|value| valid_key(value, 512));
    let version = version.filter(|value| valid_key(value, 128));
    let (Some(key), Some(version)) = (key, version) else {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid workflow cache key or version",
        ));
    };
    let version = cache_version(&scope.reference, &version, scope.host_shell);
    if state
        .store
        .lookup_workflow_cache(scope.repo_id, &scope.reference, &key, &version, false)
        .await
        .map_err(|_| unavailable())?
        .is_some()
    {
        return Err(already_exists());
    }
    blob::check_content_length(request.headers(), MAX_BYTES)?;

    tokio::time::timeout(blob::UPLOAD_TIMEOUT, async {
        let object_key = blob::new_key(scope.repo_id)?;
        let location = blob::location(state.s3.as_ref(), &object_key);
        let pending = state
            .store
            .register_cache_blob(scope.repo_id, location.clone())
            .await
            .map_err(upload_error)?;
        let (staged, size, sha256) =
            blob::stage(request.into_body(), MAX_BYTES, &state.data_dir, &pending).await?;
        let reservation = match state
            .store
            .stage_workflow_cache(
                CiCacheUpload {
                    repo_id: scope.repo_id,
                    key,
                    version,
                    location,
                    size: size as i64,
                    sha256,
                },
                pending,
                scope.reference,
                job_id,
                &token,
            )
            .await
        {
            Ok(reservation) => reservation,
            Err(error) => {
                blob::discard_local(&state.data_dir, state.s3.as_ref(), &object_key).await;
                return Err(upload_error(error));
            }
        };
        if !blob::publish_remote(state.s3.as_ref(), &object_key, staged.as_deref(), size).await {
            state.store.cancel_workflow_cache(&reservation).await;
            return Err(unavailable());
        }
        match state
            .store
            .publish_workflow_cache(&reservation, &token)
            .await
        {
            Ok(entry) => Ok(blob::created(entry)),
            Err(error) => {
                state.store.cancel_workflow_cache(&reservation).await;
                if !matches!(&error, CiCacheUploadError::Unavailable(_)) {
                    blob::discard_local(&state.data_dir, state.s3.as_ref(), &object_key).await;
                }
                Err(upload_error(error))
            }
        }
    })
    .await
    .map_err(|_| {
        api_error(
            StatusCode::REQUEST_TIMEOUT,
            "workflow cache upload timed out",
        )
    })?
}

async fn cache_scope(
    state: &RunnerService,
    token: &str,
    successful: bool,
) -> Result<(i64, WorkflowCacheScope), Response> {
    let job_id = if successful {
        state.store.successful_runner_job_for_token(token).await
    } else {
        state.store.active_runner_job_for_token(token).await
    }
    .map_err(|_| unavailable())?
    .ok_or_else(invalid_token)?;
    let scope = state
        .store
        .workflow_cache_scope(job_id)
        .await
        .map_err(|_| unavailable())?
        .ok_or_else(|| api_error(StatusCode::GONE, "repository is no longer available"))?;
    Ok((job_id, scope))
}

async fn recheck_cache_access(
    state: &RunnerService,
    token: &str,
    expected_job: i64,
    expected: &WorkflowCacheScope,
) -> Result<(), Response> {
    let (job, scope) = cache_scope(state, token, false).await?;
    if job == expected_job
        && scope.repo_id == expected.repo_id
        && scope.reference == expected.reference
        && scope.fallback == expected.fallback
        && scope.host_shell == expected.host_shell
    {
        Ok(())
    } else {
        Err(api_error(StatusCode::GONE, "job cache scope has changed"))
    }
}

fn job_token(headers: &HeaderMap) -> Result<&str, Response> {
    let token = headers
        .get(header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .filter(|token| !token.is_empty())
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "job token required"))?;
    if !token.starts_with("forged_job_") || token.len() > 256 {
        return Err(invalid_token());
    }
    Ok(token)
}

fn cache_version(reference: &str, version: &str, host_shell: bool) -> String {
    let len = reference.len();
    let digest = Sha256::digest(format!("tar-gzip-v1:{len}:{reference}{version}"));
    let prefix = if host_shell {
        HOST_SHELL_CACHE_PREFIX
    } else {
        "workflow:"
    };
    format!("{prefix}{}", hex::encode(digest))
}

fn valid_key(key: &str, max: usize) -> bool {
    !key.is_empty() && key.len() <= max && key.trim() == key && !key.contains(['\0', '\r', '\n'])
}

fn upload_error(error: CiCacheUploadError) -> Response {
    match error {
        CiCacheUploadError::Conflict => already_exists(),
        CiCacheUploadError::Forbidden => write_forbidden(),
        CiCacheUploadError::InvalidLease => invalid_token(),
        CiCacheUploadError::Maintenance => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        CiCacheUploadError::QuotaExceeded => {
            api_error(StatusCode::INSUFFICIENT_STORAGE, "storage quota exceeded")
        }
        CiCacheUploadError::Unavailable(_) => unavailable(),
    }
}

fn unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "workflow cache unavailable",
    )
}

fn invalid_token() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "invalid job token")
}

fn already_exists() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "workflow cache already exists for this key",
    )
}

fn write_forbidden() -> Response {
    api_error(
        StatusCode::FORBIDDEN,
        "this job cannot write a workflow cache",
    )
}
