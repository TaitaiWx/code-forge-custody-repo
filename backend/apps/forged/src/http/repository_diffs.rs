use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_git::{CompareError, CompareMode};
use serde::Deserialize;

use super::{api_error, private_response, repository::RepositoryState};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/compare", get(compare))
        .route("/api/repos/{owner}/{name}/commits/{hash}", get(commit))
}

async fn commit(
    State(state): State<RepositoryState>,
    Path((owner, name, hash)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_, git) = state.open_browse(&headers, &owner, &name).await?;
    let detail = git.commit_detail(&hash).await.map_err(commit_error)?;
    Ok(private_response(Json(detail).into_response()))
}

pub(super) fn commit_error(error: anyhow::Error) -> Response {
    match error.downcast_ref::<CompareError>() {
        Some(CompareError::InvalidRef | CompareError::RefNotFound) => {
            api_error(StatusCode::NOT_FOUND, "commit not found")
        }
        _ => compare_error(error),
    }
}

#[derive(Deserialize)]
struct CompareQuery {
    base: Option<String>,
    head: Option<String>,
}

async fn compare(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<CompareQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_, git) = state.open_browse(&headers, &owner, &name).await?;
    let invalid = || {
        api_error(
            StatusCode::BAD_REQUEST,
            "base and head query params required",
        )
    };
    let base = query
        .base
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(invalid)?;
    let head = query
        .head
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(invalid)?;
    let diff = git
        .compare_refs(base, head, CompareMode::Repository)
        .await
        .map_err(compare_error)?;
    Ok(private_response(Json(diff).into_response()))
}

pub(super) fn compare_error(error: anyhow::Error) -> Response {
    match error.downcast_ref::<CompareError>() {
        Some(CompareError::InvalidRef) => {
            api_error(StatusCode::BAD_REQUEST, "invalid comparison ref")
        }
        Some(CompareError::RefNotFound) => {
            api_error(StatusCode::BAD_REQUEST, "comparison ref not found")
        }
        Some(CompareError::TooLarge) => api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "comparison exceeds the response limit",
        ),
        Some(CompareError::Busy) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "comparison capacity is in use",
        ),
        Some(CompareError::TimedOut) => {
            api_error(StatusCode::SERVICE_UNAVAILABLE, "comparison timed out")
        }
        None => {
            eprintln!("repository comparison unavailable: {error:#}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "comparison unavailable")
        }
    }
}
