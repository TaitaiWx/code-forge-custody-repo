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
use forged_git::{CompareError, CompareMode, ReadRepository};
use forged_store::PullRequest;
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
    let head_sha = match comparison_snapshot(&state, &git, &pull).await? {
        Some([_, head]) => head,
        None => git
            .resolve_pull_request_comparison_head(&pull.source_branch, pull.source_repo_id)
            .await
            .map_err(compare_error)?
            .ok_or_else(|| compare_error(CompareError::RefNotFound.into()))?,
    };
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
    let diff = match comparison_snapshot(&state, &git, &pull).await? {
        Some([base, head]) => git.compare_refs(&base, &head, CompareMode::Snapshot).await,
        None => {
            git.compare_pull_request(
                &pull.target_branch,
                &pull.source_branch,
                pull.source_repo_id,
            )
            .await
        }
    }
    .map_err(compare_error)?;
    Ok(private_response(Json(diff).into_response()))
}

async fn comparison_snapshot(
    state: &RepositoryState,
    git: &ReadRepository,
    pull: &PullRequest,
) -> Result<Option<[String; 2]>, Response> {
    if pull.state == "open" {
        return Ok(None);
    }
    if let (Some(base), Some(head)) = (&pull.github_base_sha, &pull.github_head_sha) {
        return Ok(Some([base.clone(), head.clone()]));
    }
    if pull.state != "merged" {
        return Ok(None);
    }
    if let Some(entry) = state
        .store
        .latest_merge_queue_entry(pull.repo_id, pull.id)
        .await
        .map_err(super::unavailable)?
        && matches!(entry.status.as_str(), "checking" | "merged")
        && !entry.candidate_sha.is_empty()
        && pull.merge_commit.as_deref() == Some(entry.candidate_sha.as_str())
    {
        return Ok(Some([entry.base_sha, entry.head_sha]));
    }
    if let Some(tips) = git.merged_pull_tips(pull.id).await.map_err(compare_error)? {
        return Ok(Some(tips));
    }
    let range = state
        .store
        .published_merge_range(pull)
        .await
        .map_err(super::unavailable)?;
    range
        .map(Some)
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "merge comparison unavailable"))
}
