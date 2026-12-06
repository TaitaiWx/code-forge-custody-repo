use std::{fmt::Write, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::ReadableRepository;
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::{
    Prompt, RepositoryState, answer, api_error, configured, identify, private_response,
    repositories::{access, context_error, recheck_access, record_activity},
    stream_answer, truncate,
};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/ai-diagnose",
            post(diagnose),
        )
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/ai-diagnose/stream",
            post(diagnose_stream),
        )
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/diagnoses",
            get(diagnoses),
        )
}

async fn diagnose(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = access(&state, &headers, &owner, &name).await?;
    let provider = configured(&state)?;
    let id = pipeline_id(&id)?;
    let (prompt, _) = prepare_diagnosis(&state, &repo, actor.id, id, false).await?;
    recheck_access(&state, &headers, &repo, actor.id).await?;
    answer(provider, prompt, "diagnosis").await
}

async fn diagnose_stream(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    Extension(stop): Extension<CancellationToken>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = access(&state, &headers, &owner, &name).await?;
    let provider = configured(&state)?;
    let id = pipeline_id(&id)?;
    let (prompt, log_bytes) = prepare_diagnosis(&state, &repo, actor.id, id, true).await?;
    recheck_access(&state, &headers, &repo, actor.id).await?;
    record_activity(
        &state,
        repo.id,
        actor.id,
        "ai.diagnose.stream",
        &json!({"pipeline_id": id, "logs_bytes": log_bytes}),
    )
    .await;
    Ok(stream_answer(provider, prompt, stop, Duration::from_secs(90), None).await)
}

async fn diagnoses(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let id = pipeline_id(&id)?;
    state
        .store
        .repository_pipeline(repo.id, actor.id, id)
        .await
        .map_err(context_error)?
        .ok_or_else(missing_pipeline)?;
    let diagnoses = state
        .store
        .ai_diagnoses(repo.id, actor.id, id)
        .await
        .map_err(context_error)?;
    Ok(private_response(Json(diagnoses).into_response()))
}

async fn prepare_diagnosis(
    state: &RepositoryState,
    repo: &ReadableRepository,
    actor: i64,
    id: i64,
    allow_last_job: bool,
) -> Result<(Prompt, usize), Response> {
    let pipeline = state
        .store
        .repository_pipeline(repo.id, actor, id)
        .await
        .map_err(context_error)?
        .ok_or_else(missing_pipeline)?;
    let jobs = state
        .store
        .repository_pipeline_jobs(repo.id, actor, id)
        .await
        .map_err(context_error)?;
    let job = jobs
        .iter()
        .find(|job| job.status == "failure")
        .or_else(|| if allow_last_job { jobs.last() } else { None })
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "no failed job to diagnose"))?;
    let logs = state
        .store
        .repository_ai_log_tail(repo.id, actor, job.id)
        .await
        .map_err(context_error)?
        .join("\n");
    if logs.is_empty() && !allow_last_job {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "no failed job logs to diagnose",
        ));
    }
    let mut start = logs.len().saturating_sub(20_000);
    while !logs.is_char_boundary(start) {
        start += 1;
    }
    let logs = &logs[start..];
    let mut summary = format!(
        "Pipeline {}: {} · ref {} · commit {}\n",
        pipeline.id,
        pipeline.status,
        truncate(&pipeline.reference, 512),
        truncate(&pipeline.commit_sha, 12),
    );
    for job in &jobs {
        let _ = writeln!(
            summary,
            "- {}: {} (exit {})",
            truncate(&job.name, 256),
            job.status,
            job.exit_code
        );
        if summary.len() >= 5000 {
            break;
        }
    }
    Ok((
        crate::ai::ci_diagnosis::prompt(truncate(&summary, 5000), logs),
        logs.len(),
    ))
}

fn pipeline_id(value: &str) -> Result<i64, Response> {
    value
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid pipeline id"))
}

fn missing_pipeline() -> Response {
    api_error(StatusCode::NOT_FOUND, "pipeline not found")
}
