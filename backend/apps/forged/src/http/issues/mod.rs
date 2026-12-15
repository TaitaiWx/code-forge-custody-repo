mod boards;
mod metadata;
mod reactions;
mod work_tracking;

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{DiscussionKind, Issue, IssueChange, PullRequestError};
use serde::Deserialize;

use super::{
    api_error, discussion_mentions, private_response, read_json,
    repository::RepositoryState,
    write_auth::{authorize_repository_read_mutation, repository_discussion_error},
};

const BODY_LIMIT: usize = 25 << 20;
const COLLECTION: &str = "/api/repos/{owner}/{name}/issues";
const COMMENTS: &str = "/api/repos/{owner}/{name}/issues/{number}/comments";

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut collection = get(list_issues);
    let mut comments = get(list_comments);
    let mut router = Router::new();
    if writes {
        collection = collection.post(create_issue);
        comments = comments.post(add_comment);
        router = router.route(
            "/api/repos/{owner}/{name}/issues/{number}/action",
            post(act),
        );
    }
    router
        .route(COLLECTION, collection)
        .route("/api/repos/{owner}/{name}/issues/{number}", get(get_issue))
        .route(COMMENTS, comments)
        .merge(metadata::router(writes))
        .merge(boards::router(writes))
        .merge(reactions::router(writes))
        .merge(work_tracking::router(writes))
}

#[derive(Deserialize)]
pub(super) struct DiscussionQuery {
    state: Option<String>,
    view: Option<String>,
    before: Option<i64>,
    limit: Option<u16>,
}

impl DiscussionQuery {
    pub(super) fn state(&self) -> &str {
        self.state
            .as_deref()
            .filter(|s| !s.is_empty())
            .unwrap_or("open")
    }

    pub(super) async fn summary_page(
        &self,
        store: &forged_store::Store,
        kind: DiscussionKind,
        repo: i64,
        actor: Option<i64>,
    ) -> Result<Option<Response>, Response> {
        if self.view.as_deref() != Some("summary") {
            return Ok(None);
        }
        let limit = self.limit.unwrap_or(50);
        let before = self.before.unwrap_or(i64::MAX);
        if !(1..=200).contains(&limit) || before < 1 {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "invalid discussion page",
            ));
        }
        let mut items = store
            .discussion_summaries(kind, repo, actor, self.state(), before, limit + 1)
            .await
            .map_err(unavailable)?;
        let next = if items.len() > usize::from(limit) {
            items.pop();
            items.last().map(|item| item.number)
        } else {
            None
        };
        for item in &mut items {
            if let (Some(id), Some(branch)) = (item.source_repo_id, &item.source_branch)
                && let Some(name) = forged_git::fork_snapshot_branch(branch, id)
            {
                item.source_branch = Some(name.to_owned());
            }
        }
        #[derive(serde::Serialize)]
        struct Page {
            items: Vec<forged_store::DiscussionSummary>,
            next: Option<i64>,
        }
        Ok(Some(json_response(StatusCode::OK, Page { items, next })))
    }
}

async fn list_issues(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(filter): Query<DiscussionQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let actor = actor.map(|u| u.id);
    if let Some(page) = filter
        .summary_page(&state.store, DiscussionKind::Issue, repo.id, actor)
        .await?
    {
        return Ok(page);
    }
    let issues = state
        .store
        .repository_issues(repo.id, actor, filter.state())
        .await
        .map_err(unavailable)?;
    Ok(json_response(StatusCode::OK, issues))
}

async fn get_issue(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let issue = find_issue(&state, repo.id, actor.map(|u| u.id), &number).await?;
    Ok(json_response(StatusCode::OK, issue))
}

async fn list_comments(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let actor = actor.map(|u| u.id);
    let issue = find_issue(&state, repo.id, actor, &number).await?;
    let comments = state
        .store
        .repository_issue_comments(repo.id, actor, issue.id)
        .await
        .map_err(unavailable)?;
    Ok(json_response(StatusCode::OK, comments))
}

async fn find_issue(
    state: &RepositoryState,
    repo: i64,
    actor: Option<i64>,
    number: &str,
) -> Result<Issue, Response> {
    state
        .store
        .repository_issue(repo, actor, parse_number(number)?)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "issue not found"))
}

#[derive(Deserialize, Default)]
struct CreateIssue {
    title: Option<String>,
    description: Option<String>,
}

pub(super) async fn create_issue(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) =
        authorize_repository_read_mutation(&state, &headers, &owner, &name).await?;
    let input = read_json::<Option<CreateIssue>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let title = input
        .title
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "title required"))?;
    let description = input.description.as_deref().unwrap_or_default();
    if title.contains('\0') || description.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid issue text"));
    }
    let issue = state
        .store
        .create_issue(&repo, &actor, credential, title, description)
        .await
        .map_err(mutation_error)?;
    Ok(json_response(StatusCode::CREATED, issue))
}

#[derive(Deserialize, Default)]
struct Comment {
    body: Option<String>,
}

pub(super) async fn add_comment(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) =
        authorize_repository_read_mutation(&state, &headers, &owner, &name).await?;
    let number = parse_number(&number)?;
    let input = read_json::<Option<Comment>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let body = input
        .body
        .as_deref()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "body required"))?;
    if body.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid issue text"));
    }
    let comment = state
        .store
        .add_issue_comment(
            &repo,
            number,
            &actor,
            credential,
            body,
            &discussion_mentions(body),
        )
        .await
        .map_err(mutation_error)?;
    Ok(json_response(StatusCode::CREATED, comment))
}

#[derive(Deserialize, Default)]
struct Action {
    username: Option<String>,
    action: Option<String>,
}

async fn act(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) =
        authorize_repository_read_mutation(&state, &headers, &owner, &name).await?;
    let number = parse_number(&number)?;
    let input = read_json::<Option<Action>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let change = match input.action.as_deref() {
        Some("assign") => {
            let user = input
                .username
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= 255)
                .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "username required"))?;
            IssueChange::Assign(Some(user))
        }
        Some("unassign") => IssueChange::Assign(None),
        Some("close") => IssueChange::Close,
        Some("reopen") => IssueChange::Reopen,
        _ => return Err(api_error(StatusCode::BAD_REQUEST, "unknown action")),
    };
    let issue = state
        .store
        .change_issue(&repo, number, &actor, credential, change)
        .await
        .map_err(mutation_error)?;
    Ok(json_response(StatusCode::OK, issue))
}

fn parse_number(value: &str) -> Result<i64, Response> {
    value
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid number"))
}

fn json_response(status: StatusCode, payload: impl serde::Serialize) -> Response {
    private_response((status, Json(payload)).into_response())
}

fn mutation_error(error: PullRequestError) -> Response {
    repository_discussion_error(error, "issue not found", "repository issues unavailable")
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("repository issues unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "repository issues unavailable",
    )
}
