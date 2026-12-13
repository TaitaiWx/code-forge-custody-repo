use super::super::{
    api_error, private_response, repository::RepositoryState, repository_diffs::compare_error,
};
use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_git::CompareError;
use serde_json::json;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/prs/{number}/diff",
            get(pull_request),
        )
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/diff",
            get(pull_request),
        )
        .route("/api/repos/{owner}/{name}/prs/{number}/head", get(head))
        .route("/api/repos/{owner}/{name}/pulls/{number}/head", get(head))
}

async fn head(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let actor = actor.ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    let pull = super::load_from(&state, repository.id, number).await?;
    let (_, git) = state
        .open_authorized(repository, Some(actor.id), false)
        .await?;
    let head_sha = git
        .resolve_pull_request_comparison_head(&pull.source_branch, pull.source_repo_id)
        .await
        .map_err(compare_error)?
        .ok_or_else(|| compare_error(CompareError::RefNotFound.into()))?;
    Ok(private_response(
        Json(json!({ "head_sha": head_sha })).into_response(),
    ))
}

async fn pull_request(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, pull) = super::load(&state, &headers, &owner, &name, number).await?;
    let (current, git) = state.open_browse(&headers, &owner, &name).await?;
    if current.id != repository.id {
        return Err(api_error(StatusCode::CONFLICT, "repository moved"));
    }
    let snapshot = pull
        .github_base_sha
        .as_deref()
        .zip(pull.github_head_sha.as_deref())
        .filter(|_| pull.state != "open");
    let (base, head) = snapshot.unwrap_or((&pull.target_branch, &pull.source_branch));
    let diff = git
        .compare_pull_request(base, head, pull.source_repo_id)
        .await
        .map_err(compare_error)?;
    Ok(private_response(Json(diff).into_response()))
}
