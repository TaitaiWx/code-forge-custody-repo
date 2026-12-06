mod boards;
mod metadata;
mod reactions;

use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{Issue, IssueChange, PullRequestError};
use serde::Deserialize;

use super::{
    api_error, discussion_mentions, mention_mail, private_response, read_json,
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
}

#[derive(Deserialize)]
struct IssueFilter {
    state: Option<String>,
}

async fn list_issues(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(filter): Query<IssueFilter>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let filter = filter
        .state
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("open");
    let issues = state
        .store
        .repository_issues(repo.id, actor.map(|u| u.id), filter)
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
    let (comment, notification_ids) = state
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
    mention_mail::schedule(&state, actor.id, notification_ids);
    Ok(json_response(StatusCode::CREATED, comment))
}

#[derive(Deserialize, Default)]
struct Action {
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
