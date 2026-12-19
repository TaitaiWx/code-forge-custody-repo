mod artifacts;
mod cache;
mod management;
mod scan_reports;
mod secrets;
mod source;

pub(crate) use artifacts::recover_runner_artifacts;
pub(crate) use cache::recover_workflow_cache;
pub(super) use management::router as management_router;

use std::{path::PathBuf, sync::Arc, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post, put},
};
use forged_store::{
    MAX_RUNNER_LOG_LINE_BYTES, MAX_RUNNER_LOG_LINES, RUNNER_HEARTBEAT_GRACE, RUNNER_JOB_LEASE,
    Runner, RunnerClaim, RunnerCompletion, RunnerExecutor, RunnerJobContext, RunnerJobLog, Store,
};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use crate::Config;

use super::{api_error, private_response, read_json, security_headers};

const JOB_TOKEN_HEADER: &str = "x-job-token";
const PINNED_WORKFLOW_HEADER: &str = "x-forge-merge-queue";
const SHA256_SOURCE_HEADER: &str = "x-forge-git-sha256";
const SERVICE_LEVEL_HEADER: &str = "x-forge-ci-service-level";
const LEASE_SWEEP_INTERVAL: Duration = Duration::from_secs(10);

#[derive(Clone)]
struct RunnerService {
    lfs_downloads: tokio::sync::mpsc::Sender<i64>,
    store: Store,
    repositories: Arc<PathBuf>,
    data_dir: Arc<PathBuf>,
    protect_secrets: bool,
    s3: Option<forged_objectstore::S3>,
    uploads: tokio_util::task::TaskTracker,
    executor: RunnerExecutor,
    auto_diagnosis: Option<crate::ai::Provider>,
}

pub(crate) fn router(
    store: Store,
    config: &Config,
    s3: Option<forged_objectstore::S3>,
    uploads: tokio_util::task::TaskTracker,
) -> Router {
    protocol_router(store, config, s3, uploads, RunnerExecutor::External)
}

pub(crate) fn local_router(
    store: Store,
    config: &Config,
    s3: Option<forged_objectstore::S3>,
    uploads: tokio_util::task::TaskTracker,
    executor: RunnerExecutor,
) -> Router {
    protocol_router(store, config, s3, uploads, executor)
}

fn protocol_router(
    store: Store,
    config: &Config,
    s3: Option<forged_objectstore::S3>,
    uploads: tokio_util::task::TaskTracker,
    executor: RunnerExecutor,
) -> Router {
    let auto_diagnosis = if config.ai_auto_diagnose_failures {
        match crate::ai::Provider::configure(config) {
            Ok(provider @ Some(_)) => provider,
            Ok(None) | Err(_) => {
                eprintln!("automatic CI diagnosis requires a configured AI provider");
                None
            }
        }
    } else {
        None
    };
    Router::new()
        .route("/api/runners/heartbeat", post(heartbeat))
        .route("/api/runners/claim", post(claim))
        .route("/api/runners/jobs/{id}/source", get(source::pack))
        .route("/api/runners/jobs/{id}/lfs", get(source::lfs))
        .route("/api/runners/jobs/{id}/workflow", get(source::workflow))
        .route("/api/runners/jobs/{id}/variables", get(secrets::variables))
        .route("/api/runners/jobs/{id}/log", post(append_log))
        .route("/api/runners/jobs/{id}/status", post(status))
        .route("/api/ci/workflow-cache/lookup", post(cache::lookup))
        .route("/api/ci/workflow-cache/{id}", get(cache::download))
        .route("/api/ci/workflow-cache", put(cache::upload))
        .route("/api/ci/dependency-report", put(scan_reports::dependency))
        .route("/api/ci/sast-report", put(scan_reports::sast))
        .route("/api/ci/artifacts/{name}", put(artifacts::upload))
        .route(
            "/api/ci/artifacts/download/by-name/{name}",
            get(artifacts::download),
        )
        .layer(axum::middleware::map_response(security_headers))
        .with_state(RunnerService {
            lfs_downloads: super::lfs::track_downloads(store.clone(), &uploads),
            store,
            repositories: Arc::new(config.repos_dir()),
            data_dir: Arc::new(config.data_dir.clone()),
            protect_secrets: config.ci_protect_secrets,
            s3,
            uploads,
            executor,
            auto_diagnosis,
        })
}

pub(crate) async fn recover_expired_leases(store: Store, shutdown: CancellationToken) {
    let mut tick = tokio::time::interval(LEASE_SWEEP_INTERVAL);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            _ = tick.tick() => (),
        }
        let result = tokio::select! {
            biased;
            _ = shutdown.cancelled() => break,
            result = store.expire_runner_leases(Timestamp::now()) => result,
        };
        if let Err(error) = result {
            eprintln!("could not expire CI runner leases: {error:#}");
        }
    }
}

async fn heartbeat(
    State(state): State<RunnerService>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let runner = state.authenticate(&headers).await?;
    state.allow_mutation().await?;
    if !state
        .store
        .heartbeat_runner(runner.id)
        .await
        .map_err(store_unavailable)?
    {
        return Err(unauthorized_runner());
    }
    Ok(private_response(
        Json(json!({
            "ok": true,
            "runner_id": runner.id,
            "runner": runner.name,
            "labels": (!runner.labels.is_empty()).then_some(runner.labels),
            "grace_secs": RUNNER_HEARTBEAT_GRACE.as_secs(),
        }))
        .into_response(),
    ))
}

async fn claim(
    State(state): State<RunnerService>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let pinned = headers
        .get(PINNED_WORKFLOW_HEADER)
        .is_some_and(|value| value == "1");
    let sha256 = headers
        .get(SHA256_SOURCE_HEADER)
        .is_some_and(|value| value == "1");
    let target = headers
        .get("x-forge-execution-target")
        .map(|v| v.to_str().unwrap_or("invalid"))
        .unwrap_or_default();
    let supported_service_level = match headers
        .get(SERVICE_LEVEL_HEADER)
        .and_then(|value| value.to_str().ok())
    {
        Some("1") => 1,
        Some("2") => 2,
        Some("3") => 3,
        _ => 0,
    };
    let deadline = headers
        .get("prefer")
        .is_some_and(|value| value == "wait=2")
        .then(|| tokio::time::Instant::now() + Duration::from_secs(2));
    let mut backoff = Duration::from_millis(8);
    let job = loop {
        let runner = state.authenticate(&headers).await?;
        state.allow_mutation().await?;
        if runner.executor == "external" {
            let trusted = headers
                .get("x-forge-trusted-repo")
                .and_then(|v| v.to_str().ok())
                .and_then(|s| s.parse::<i64>().ok());
            if !runner.accepts_target(target)
                || (matches!(runner.execution_target(), Some("shell" | "ssh"))
                    && runner.repo_id != trusted)
            {
                let error = Json(
                    json!({"error":"runner target does not match registered labels or repository scope"}),
                );
                return Err(private_response(
                    (StatusCode::FORBIDDEN, error).into_response(),
                ));
            }
        }
        if runner.poll_heartbeat_due()
            && !state
                .store
                .heartbeat_runner(runner.id)
                .await
                .map_err(store_unavailable)?
        {
            return Err(unauthorized_runner());
        }
        if !runner.disabled_reason.is_empty() {
            return Err(private_response(
                (
                    StatusCode::FORBIDDEN,
                    Json(json!({"error": format!("runner disabled: {}", runner.disabled_reason)})),
                )
                    .into_response(),
            ));
        }
        let changed = state.store.runner_jobs_changed();
        let outcome = state
            .store
            .claim_next_job_for_runner(&runner, pinned, sha256, supported_service_level)
            .await
            .map_err(store_unavailable)?;
        if let RunnerClaim::Job(job) = outcome {
            break job;
        }
        let mut response = StatusCode::NO_CONTENT.into_response();
        if let Some(deadline) = deadline {
            let now = tokio::time::Instant::now();
            let contended = matches!(outcome, RunnerClaim::Contended);
            let wake = if contended {
                let wake = deadline.min(now + backoff);
                backoff = (backoff * 2).min(Duration::from_millis(128));
                wake
            } else {
                deadline
            };
            if now < deadline {
                tokio::select! {
                    _=changed=>{},
                    _=state.store.runner_claim_finished(),if contended=>{},
                    _=tokio::time::sleep_until(wake)=>{},
                }
                if tokio::time::Instant::now() < deadline {
                    continue;
                }
            }
            response.headers_mut().insert(
                "preference-applied",
                axum::http::HeaderValue::from_static("wait=2"),
            );
        }
        return Ok(private_response(response));
    };
    Ok(private_response(
        Json(json!({
            "job": {
                "id": job.job_id,
                "name": job.name,
                "image": job.image,
                "matrix_key": job.matrix_key,
                "runner_service_level": job.runner_service_level,
                "labels": job.labels,
                "execution_target": target,
                "pipeline_id": job.pipeline_id,
                "repo_id": job.repo_id,
                "repo": {"owner": job.repo_owner, "name": job.repo_name},
                "ref": job.reference,
                "commit_sha": job.commit_sha,
                "workflow": job.workflow,
                "trigger": job.trigger,
                "clone_url": format!("/{}/{}.git", job.repo_owner, job.repo_name),
            },
            "token": job.job_token,
            "token_ttl_secs": RUNNER_JOB_LEASE.as_secs(),
        }))
        .into_response(),
    ))
}

#[derive(Deserialize)]
struct LogBatch {
    lines: Option<Vec<LogLine>>,
}

#[derive(Deserialize)]
struct LogLine {
    stream: Option<String>,
    line: Option<String>,
}

async fn append_log(
    State(state): State<RunnerService>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let access = state.job_access(request.headers(), &id).await?;
    state.allow_mutation().await?;
    let batch: LogBatch = read_json(request, 1 << 20).await?;
    let lines = batch.lines.unwrap_or_default();
    if lines.len() > MAX_RUNNER_LOG_LINES {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "too many runner log lines",
        ));
    }
    if lines.iter().any(|line| {
        line.line
            .as_ref()
            .is_some_and(|text| text.len() > MAX_RUNNER_LOG_LINE_BYTES)
    }) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "runner log line too long",
        ));
    }
    let rows: Vec<_> = lines
        .iter()
        .map(|row| RunnerJobLog {
            stream: row.stream.as_deref().unwrap_or("stdout"),
            line: row.line.as_deref().unwrap_or_default(),
        })
        .collect();
    let current = state
        .store
        .append_runner_job_logs(access.runner_id, access.job_id, &access.token, &rows)
        .await
        .map_err(store_unavailable)?;
    job_written(current)
}

#[derive(Deserialize)]
struct JobStatus {
    status: String,
    #[serde(default)]
    exit_code: i64,
}

async fn status(
    State(state): State<RunnerService>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let access = state.job_credentials(request.headers(), &id).await?;
    let watch = request
        .headers()
        .get("prefer")
        .is_some_and(|v| v == "wait=12")
        .then(|| state.store.runner_job_canceled(access.job_id));
    state.require_lease(&access).await?;
    let update: JobStatus = read_json(request, 4096).await?;
    if update.status == "running"
        && let Some(canceled) = watch
    {
        let _ = tokio::time::timeout(Duration::from_secs(12), canceled).await;
    }
    state.allow_mutation().await?;
    let current = match update.status.as_str() {
        "running" => {
            let renewed = state
                .store
                .renew_runner_lease(access.runner_id, access.job_id, &access.token)
                .await
                .map_err(store_unavailable)?;
            renewed
                && state
                    .store
                    .heartbeat_runner(access.runner_id)
                    .await
                    .map_err(store_unavailable)?
        }
        "success" | "failure" | "canceled" => {
            let completion = state
                .store
                .complete_external_job(
                    access.runner_id,
                    access.job_id,
                    &access.token,
                    &update.status,
                    update.exit_code,
                )
                .await
                .map_err(store_unavailable)?;
            match completion {
                RunnerCompletion::Rejected => false,
                RunnerCompletion::Replayed => true,
                RunnerCompletion::Recorded {
                    pipeline_id,
                    finished_at,
                } => {
                    if update.status == "failure"
                        && let Some(provider) = &state.auto_diagnosis
                    {
                        crate::ai::ci_diagnosis::schedule(
                            &state.uploads,
                            &state.store,
                            provider,
                            pipeline_id,
                            access.job_id,
                            finished_at,
                        );
                    }
                    true
                }
            }
        }
        _ => return Err(api_error(StatusCode::BAD_REQUEST, "invalid job status")),
    };
    job_written(current)
}

struct JobAccess {
    runner_id: i64,
    job_id: i64,
    token: String,
}

impl RunnerService {
    async fn authenticate(&self, headers: &HeaderMap) -> Result<Runner, Response> {
        let token = headers
            .get(header::AUTHORIZATION)
            .and_then(|value| value.to_str().ok())
            .and_then(|value| value.strip_prefix("Bearer "))
            .filter(|token| token.starts_with("forged_runner_") && token.len() <= 256)
            .ok_or_else(unauthorized_runner)?;
        self.store
            .find_runner_by_token(token)
            .await
            .map_err(store_unavailable)?
            .filter(|runner| runner.executor == self.executor.as_str())
            .ok_or_else(unauthorized_runner)
    }

    async fn allow_mutation(&self) -> Result<(), Response> {
        match self
            .store
            .storage_maintenance_message()
            .await
            .map_err(store_unavailable)?
        {
            Some(_) => Err(api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Forge is in maintenance mode",
            )),
            None => Ok(()),
        }
    }

    async fn job_credentials(&self, headers: &HeaderMap, job: &str) -> Result<JobAccess, Response> {
        let runner = self.authenticate(headers).await?;
        let job_id = job
            .parse::<i64>()
            .ok()
            .filter(|id| *id > 0)
            .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid job id"))?;
        let token = headers
            .get(JOB_TOKEN_HEADER)
            .and_then(|value| value.to_str().ok())
            .filter(|token| !token.is_empty() && token.len() <= 256)
            .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "job token required"))?;
        Ok(JobAccess {
            runner_id: runner.id,
            job_id,
            token: token.to_owned(),
        })
    }

    async fn running_job(
        &self,
        headers: &HeaderMap,
        job: &str,
    ) -> Result<(JobAccess, RunnerJobContext), Response> {
        let access = self.job_credentials(headers, job).await?;
        let context = self.context(&access).await?;
        Ok((access, context))
    }

    async fn job_access(&self, headers: &HeaderMap, job: &str) -> Result<JobAccess, Response> {
        let access = self.job_credentials(headers, job).await?;
        self.require_lease(&access).await?;
        Ok(access)
    }

    async fn require_lease(&self, access: &JobAccess) -> Result<(), Response> {
        if self
            .store
            .check_runner_lease(access.runner_id, access.job_id, &access.token)
            .await
            .map_err(store_unavailable)?
            .is_none()
        {
            return Err(lease_lost());
        }
        Ok(())
    }

    async fn context(&self, access: &JobAccess) -> Result<RunnerJobContext, Response> {
        self.store
            .runner_job_context(access.runner_id, access.job_id, &access.token)
            .await
            .map_err(store_unavailable)?
            .ok_or_else(lease_lost)
    }
}

fn unauthorized_runner() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "invalid runner token")
}

fn lease_lost() -> Response {
    api_error(StatusCode::GONE, "job lease is no longer valid")
}

fn store_unavailable(error: anyhow::Error) -> Response {
    eprintln!("CI runner data unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "runner service unavailable",
    )
}

fn job_written(current: bool) -> Result<Response, Response> {
    current
        .then(|| private_response(StatusCode::NO_CONTENT.into_response()))
        .ok_or_else(lease_lost)
}
