mod auto_merge;
mod codeowners;
mod cross_fork;
mod diff;
mod git;
mod lifecycle;
mod merge;
mod queue;
pub(super) mod reviews;
mod suggestions;

pub(crate) use auto_merge::run as run_auto_merge;
pub(super) use lifecycle::{comment as add_comment, create as create_request};
pub(crate) use queue::run_merge_queue;

use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::{
    MergeQueueEntry, OrganizationApprovals, PullRequest, PullRequestAutoMerge, PullRequestError,
    ReadableRepository, RepositoryLabel,
};
use serde::Serialize;

use super::{api_error, private_response, repository::RepositoryState};

fn merge_blocked(reason: &str) -> Response {
    private_response(
        (
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({"error": format!("merge blocked: {reason}")})),
        )
            .into_response(),
    )
}

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut router = Router::new()
        .merge(diff::router())
        .merge(queue::read_router())
        .merge(reviews::router(writes))
        .route("/api/repos/{owner}/{name}/prs", get(list))
        .route("/api/repos/{owner}/{name}/pulls", get(list))
        .route("/api/repos/{owner}/{name}/prs/{number}", get(detail))
        .route("/api/repos/{owner}/{name}/pulls/{number}", get(detail))
        .route(
            "/api/repos/{owner}/{name}/prs/{number}/comments",
            get(comments),
        )
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/comments",
            get(comments),
        );
    if writes {
        router = router
            .merge(lifecycle::router())
            .merge(queue::write_router())
            .merge(auto_merge::router())
            .merge(cross_fork::router())
            .merge(suggestions::router());
    }
    router
}

#[derive(Serialize)]
struct Summary<'a> {
    #[serde(flatten)]
    request: &'a PullRequest,
    #[serde(skip_serializing_if = "Option::is_none")]
    source_branch_name: Option<&'a str>,
}

impl<'a> From<&'a PullRequest> for Summary<'a> {
    fn from(request: &'a PullRequest) -> Self {
        Self {
            request,
            source_branch_name: request
                .source_repo_id
                .and_then(|id| forged_git::fork_snapshot_branch(&request.source_branch, id)),
        }
    }
}

#[derive(Serialize)]
struct Detail<'a> {
    #[serde(flatten)]
    summary: Summary<'a>,
    labels: Vec<RepositoryLabel>,
    #[serde(skip_serializing_if = "Option::is_none")]
    auto_merge: Option<PullRequestAutoMerge>,
    #[serde(skip_serializing_if = "is_false")]
    merge_queue_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    merge_queue_entry: Option<MergeQueueEntry>,
    #[serde(skip_serializing_if = "is_false")]
    can_manage_merge_queue: bool,
    #[serde(skip_serializing_if = "is_false")]
    can_refresh_fork: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    organization_approvals: Option<OrganizationApprovals>,
}

fn is_false(value: &bool) -> bool {
    !*value
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<super::issues::DiscussionQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    if let Some(page) = query
        .summary_page(
            &state.store,
            forged_store::DiscussionKind::PullRequest,
            repo.id,
            actor.map(|u| u.id),
        )
        .await?
    {
        return Ok(page);
    }
    let wanted = query.state();
    let requests = state
        .store
        .list_pull_requests(repo.id, wanted)
        .await
        .map_err(unavailable)?;
    let rows: Vec<_> = requests.iter().map(Summary::from).collect();
    Ok(private_response(Json(rows).into_response()))
}

async fn detail(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let request = load_from(&state, repo.id, number).await?;
    let labels = state
        .store
        .pull_request_labels(repo.id, actor.as_ref().map(|user| user.id), request.id)
        .await
        .map_err(unavailable)?;
    let auto_merge = state
        .store
        .pull_request_auto_merge(repo.id, request.id)
        .await
        .map_err(unavailable)?;
    let branch = &request.target_branch;
    let queue_setting = state
        .store
        .merge_queue_setting(repo.id, branch)
        .await
        .map_err(unavailable)?;
    let merge_queue_entry = state
        .store
        .latest_merge_queue_entry(repo.id, request.id)
        .await
        .map_err(unavailable)?;
    let merge_queue_required = !queue_setting.workflow.is_empty();
    let can_manage_merge_queue =
        actor.is_some() && repo.can_write && (merge_queue_required || merge_queue_entry.is_some());
    let can_refresh_fork = if state.receive.is_some()
        && let Some(viewer) = &actor
    {
        cross_fork::can_refresh(&state, &repo, &request, viewer.id).await
    } else {
        false
    };
    let mut organization_approvals = None;
    if request.state == "open"
        && state
            .store
            .push_approval_root(repo.id)
            .await
            .map_err(unavailable)?
            .is_some()
        && let Ok((current, git)) = state
            .open_browse(&headers, &repo.namespace, &repo.name)
            .await
        && current.id == repo.id
        && let Ok(Some(head)) = git
            .resolve_pull_request_head(&request.source_branch, request.source_repo_id)
            .await
        && let Ok(advertised) = queue::target_is_advertised_default(&git, branch).await
    {
        organization_approvals = state
            .store
            .pull_request_organization_approvals(repo.id, request.id, branch, &head, advertised)
            .await
            .map_err(unavailable)?;
    }
    Ok(private_response(
        Json(Detail {
            summary: Summary::from(&request),
            labels,
            auto_merge,
            merge_queue_required,
            merge_queue_entry,
            can_manage_merge_queue,
            can_refresh_fork,
            organization_approvals,
        })
        .into_response(),
    ))
}

async fn comments(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, request) = load(&state, &headers, &owner, &name, number).await?;
    let rows = state
        .store
        .list_pull_request_comments(repo.id, request.id)
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(rows).into_response()))
}

async fn load(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    number: i64,
) -> Result<(ReadableRepository, PullRequest), Response> {
    let (repo, _) = state.authorize(headers, owner, name, false).await?;
    let request = load_from(state, repo.id, number).await?;
    Ok((repo, request))
}

async fn load_from(
    state: &RepositoryState,
    repo_id: i64,
    number: i64,
) -> Result<PullRequest, Response> {
    state
        .store
        .pull_request(repo_id, number)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "PR not found"))
}

fn mutation_error(error: PullRequestError) -> Response {
    use PullRequestError::*;
    match error {
        NotFound => api_error(StatusCode::NOT_FOUND, "PR not found"),
        Changed => api_error(
            StatusCode::CONFLICT,
            "pull request or repository changed; reload and retry",
        ),
        Forbidden => api_error(
            StatusCode::FORBIDDEN,
            "only the author or a maintainer can change pull request state",
        ),
        Unauthorized => api_error(
            StatusCode::UNAUTHORIZED,
            "authorization changed; retry the request",
        ),
        Archived => api_error(StatusCode::FORBIDDEN, "repository is archived"),
        Maintenance(text) => private_response(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({"error": text})),
            )
                .into_response(),
        ),
        InvalidState => api_error(
            StatusCode::BAD_REQUEST,
            "pull request state does not allow this change",
        ),
        Unavailable(error) => unavailable(error),
    }
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("pull request unavailable: {error:#}");
    api_error(StatusCode::SERVICE_UNAVAILABLE, "pull request unavailable")
}
