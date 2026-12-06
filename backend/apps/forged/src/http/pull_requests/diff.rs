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
    let diff = git
        .compare_pull_request(
            &pull.target_branch,
            &pull.source_branch,
            pull.source_repo_id,
        )
        .await
        .map_err(compare_error)?;
    Ok(private_response(Json(diff).into_response()))
}
