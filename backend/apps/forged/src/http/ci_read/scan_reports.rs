use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::{Deserialize, Serialize};

use crate::{Config, dependency_rescan};

use super::{
    RepositoryState, api_error, positive_id, private_response, read_error, repository_access,
};

#[derive(Clone)]
struct AdvisorySource(Result<Option<Arc<str>>, Arc<str>>);

#[derive(Deserialize)]
struct ScanPath {
    owner: String,
    name: String,
    id: String,
    job_id: Option<String>,
}

pub(super) fn router(config: &Config) -> Router<RepositoryState> {
    let source = dependency_rescan::source(config)
        .map(|value| value.map(Arc::from))
        .map_err(|error| Arc::from(error.to_string()));
    let dependency_reports = Router::new()
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/dependency-reports",
            get(dependency),
        )
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/dependency-reports/{job_id}",
            get(dependency),
        )
        .layer(Extension(AdvisorySource(source)));
    Router::new()
        .merge(dependency_reports)
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/sast-reports",
            get(sast),
        )
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/sast-reports/{job_id}",
            get(sast),
        )
}

async fn dependency(
    State(state): State<RepositoryState>,
    Path(path): Path<ScanPath>,
    Extension(AdvisorySource(source)): Extension<AdvisorySource>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor, pipeline) = pipeline_access(&state, &headers, &path, false).await?;
    let job = job_id(&path)?;
    let source =
        source.map_err(|error| report_error(error, "could not read dependency reports"))?;
    let reports = state
        .store
        .dependency_scan_reports(repo, actor, pipeline, job, source.as_deref())
        .await
        .map_err(|error| report_error(error, "could not read dependency reports"))?;
    report_response(reports, job, "dependency report not found")
}

async fn sast(
    State(state): State<RepositoryState>,
    Path(path): Path<ScanPath>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor, pipeline) = pipeline_access(&state, &headers, &path, true).await?;
    let job = job_id(&path)?;
    let reports = state
        .store
        .sast_scan_reports(repo, actor, pipeline, job)
        .await
        .map_err(|error| report_error(error, "could not read SAST reports"))?;
    report_response(reports, job, "SAST report not found")
}

async fn pipeline_access(
    state: &RepositoryState,
    headers: &HeaderMap,
    path: &ScanPath,
    sast: bool,
) -> Result<(i64, i64, i64), Response> {
    let (repo, actor) = repository_access(state, headers, &path.owner, &path.name).await?;
    if sast
        && !state
            .store
            .can_read_sast_scan_reports(repo, actor)
            .await
            .map_err(|error| report_error(error, "could not read SAST reports"))?
    {
        return Err(api_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    let id = positive_id(&path.id, "invalid pipeline id")?;
    state
        .store
        .repository_pipeline(repo, actor, id)
        .await
        .map_err(|error| read_error(error, "could not load pipeline"))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "pipeline not found"))?;
    Ok((repo, actor, id))
}

fn job_id(path: &ScanPath) -> Result<Option<i64>, Response> {
    path.job_id
        .as_deref()
        .map(|id| positive_id(id, "invalid job id"))
        .transpose()
}

fn report_response<T: Serialize>(
    reports: Vec<T>,
    job: Option<i64>,
    missing: &'static str,
) -> Result<Response, Response> {
    let response = match job {
        Some(_) => Json(
            reports
                .into_iter()
                .next()
                .ok_or_else(|| api_error(StatusCode::NOT_FOUND, missing))?,
        )
        .into_response(),
        None => Json(reports).into_response(),
    };
    Ok(private_response(response))
}

fn report_error(error: impl std::fmt::Display, message: &'static str) -> Response {
    eprintln!("{message}: {error}");
    api_error(StatusCode::SERVICE_UNAVAILABLE, message)
}
