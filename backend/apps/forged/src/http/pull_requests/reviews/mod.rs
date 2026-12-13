mod access;

use anyhow::Result;
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use forged_store::{
    PullRequest, PullRequestError, PullRequestReviewError, ReviewChange, ReviewChangeResult,
    ReviewComment, ReviewCommentInput, ReviewVerdict,
};
use serde::Deserialize;

use crate::http::{RepositoryState, api_error, private_response, read_json, write_auth};

use self::access::{Mutation, advertised_target};

const MAX_BODY: usize = 1024 * 1024;
const MAX_COMMENTS: usize = 500;
const MAX_LINE: i64 = 10_000_000;

type PullPath = (String, String, i64);

pub(in crate::http) async fn publish_ai_comments(
    state: &RepositoryState,
    headers: &HeaderMap,
    path: &PullPath,
    actor: i64,
    (expected, (target_tip, head)): (&PullRequest, (&str, &str)),
    comments: &[ReviewCommentInput<'_>],
    automatic_model: Option<&str>,
) -> Result<Vec<ReviewComment>, Response> {
    let mutation = Mutation::begin(state, headers, path).await?;
    mutation
        .check_ai_review(actor, expected, target_tip, head)
        .await?;
    match mutation
        .execute(
            state,
            headers,
            ReviewChange::AiComments {
                inputs: comments,
                head,
                automatic_model,
            },
        )
        .await?
    {
        ReviewChangeResult::Comments(comments) => Ok(comments),
        _ => Err(unavailable(anyhow::anyhow!("unexpected AI review result"))),
    }
}

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut router = Router::new();
    for collection in ["prs", "pulls"] {
        let base = format!("/api/repos/{{owner}}/{{name}}/{collection}/{{number}}");
        let comments = if writes && collection == "prs" {
            get(comments).post(add_comment)
        } else {
            get(comments)
        };
        router = router
            .route(&format!("{base}/reviews"), comments)
            .route(&format!("{base}/reviews/list"), get(reviews));
        if writes {
            router = router
                .route(&format!("{base}/reviews/submit"), post(submit))
                .route(&format!("{base}/threads/resolve"), post(resolve_thread))
                .route(&format!("{base}/threads/unresolve"), post(unresolve_thread))
                .route(
                    &format!("{base}/reviewers/{{reviewer}}/verdict"),
                    delete(dismiss),
                );
        }
    }
    let reviewers = get(reviewers);
    let reviewers = if writes {
        reviewers.post(request_reviewer)
    } else {
        reviewers
    };
    let mut router = router.route(
        "/api/repos/{owner}/{name}/prs/{number}/reviewers",
        reviewers,
    );
    if writes {
        router = router
            .route(
                "/api/repos/{owner}/{name}/prs/{number}/reviewers/{reviewer}",
                delete(remove_reviewer),
            )
            .route(
                "/api/repos/{owner}/{name}/prs/{number}/review-action",
                post(decide),
            );
    }
    router
}

async fn comments(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<PullPath>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_, pr) = super::load(&state, &headers, &owner, &name, number).await?;
    let comments = state
        .store
        .pull_request_review_comments(pr.id)
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(comments).into_response()))
}

async fn reviews(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<PullPath>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_, pr) = super::load(&state, &headers, &owner, &name, number).await?;
    let reviews = state
        .store
        .pull_request_reviews(pr.id)
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(reviews).into_response()))
}

async fn reviewers(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<PullPath>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = write_auth::identify(&state.store, &headers)
        .await?
        .ok_or_else(unauthorized)?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
    let pr = state
        .store
        .pull_request(repo.id, number)
        .await
        .map_err(unavailable)?
        .ok_or_else(pr_not_found)?;
    let mut reviewers = state
        .store
        .pull_request_reviewers(pr.id)
        .await
        .map_err(unavailable)?;
    if !reviewers.is_empty()
        && state
            .store
            .pull_request_reviewers_check_head(
                repo.id,
                &pr,
                advertised_target(&git, &pr.target_branch)
                    .await
                    .map_err(unavailable)?,
            )
            .await
            .map_err(unavailable)?
    {
        let head = git
            .resolve_pull_request_head(&pr.source_branch, pr.source_repo_id)
            .await
            .map_err(unavailable)?;
        for reviewer in &mut reviewers {
            reviewer.mark_stale(head.as_deref());
        }
    }
    Ok(private_response(Json(reviewers).into_response()))
}

#[derive(Deserialize)]
struct InlineComment {
    file: String,
    #[serde(default)]
    line: i64,
    #[serde(default)]
    start_line: i64,
    #[serde(default)]
    side: String,
    head_sha: Option<String>,
    body: String,
}

impl InlineComment {
    fn validate(&self) -> Result<ReviewCommentInput<'_>, Response> {
        check_file_line(&self.file, self.line)?;
        if self.start_line < 0 || self.start_line > self.line {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "start_line must be between zero and line",
            ));
        }
        if self.body.trim().is_empty() || self.body.contains('\0') {
            return Err(api_error(StatusCode::BAD_REQUEST, "comment body required"));
        }
        Ok(ReviewCommentInput {
            file: &self.file,
            line: self.line,
            start_line: self.start_line,
            side: if self.side == "old" { "old" } else { "new" },
            body: &self.body,
        })
    }
}

async fn add_comment(
    State(state): State<RepositoryState>,
    Path(path): Path<PullPath>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let input = read_json::<InlineComment>(request, MAX_BODY).await?;
    let comment = input.validate()?;
    let mutation = Mutation::begin(&state, &headers, &path).await?;
    let source_head = mutation.source_head().await?;
    if let Some(expected) = input.head_sha.as_deref().filter(|head| !head.is_empty())
        && source_head.as_deref() != Some(expected)
    {
        return Err(api_error(
            StatusCode::CONFLICT,
            "pull request head changed; reload the diff",
        ));
    }
    let result = mutation
        .execute(
            &state,
            &headers,
            ReviewChange::Comment {
                input: comment,
                source_head: source_head.as_deref(),
            },
        )
        .await?;
    Ok(private_response(
        (StatusCode::CREATED, Json(result)).into_response(),
    ))
}

#[derive(Deserialize)]
struct Submit {
    verdict: String,
    head_sha: Option<String>,
    body: Option<String>,
    comments: Option<Vec<InlineComment>>,
}

async fn submit(
    State(state): State<RepositoryState>,
    Path(path): Path<PullPath>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let input = read_json::<Submit>(request, MAX_BODY).await?;
    let body = input.body.as_deref().unwrap_or_default();
    let inputs = input.comments.as_deref().unwrap_or_default();
    let verdict = match input.verdict.trim().to_ascii_lowercase().as_str() {
        "approve" => ReviewVerdict::Approve,
        "request_changes" => ReviewVerdict::RequestChanges,
        "comment" if !body.trim().is_empty() || !inputs.is_empty() => ReviewVerdict::Comment,
        "comment" => return Err(api_error(StatusCode::BAD_REQUEST, "empty review")),
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "verdict must be approve, request_changes or comment",
            ));
        }
    };
    if inputs.len() > MAX_COMMENTS || body.contains('\0') {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid review body or too many inline comments",
        ));
    }
    let comments = inputs
        .iter()
        .map(InlineComment::validate)
        .collect::<Result<Vec<_>, _>>()?;
    let change = Mutation::begin(&state, &headers, &path).await?;
    let head = change.head(&state).await?;
    let result = change
        .execute(
            &state,
            &headers,
            ReviewChange::Submit {
                verdict,
                body,
                head: head.as_review_head(input.head_sha.as_deref()),
                comments: &comments,
            },
        )
        .await?;
    Ok(private_response(
        (StatusCode::CREATED, Json(result)).into_response(),
    ))
}

#[derive(Deserialize)]
struct ReviewThread {
    file: String,
    side: Option<String>,
    #[serde(default)]
    line: i64,
}

async fn resolve_thread(
    State(state): State<RepositoryState>,
    Path(path): Path<PullPath>,
    request: Request,
) -> Result<Response, Response> {
    set_thread(state, path, request, true).await
}

async fn unresolve_thread(
    State(state): State<RepositoryState>,
    Path(path): Path<PullPath>,
    request: Request,
) -> Result<Response, Response> {
    set_thread(state, path, request, false).await
}

async fn set_thread(
    state: RepositoryState,
    path: PullPath,
    request: Request,
    resolved: bool,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let input = read_json::<ReviewThread>(request, MAX_BODY).await?;
    check_file_line(&input.file, input.line)?;
    if !matches!(input.side.as_deref(), None | Some("old" | "new")) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "side must be old or new",
        ));
    }
    let result = Mutation::begin(&state, &headers, &path)
        .await?
        .execute(
            &state,
            &headers,
            ReviewChange::SetThread {
                file: &input.file,
                line: input.line,
                side: input.side.as_deref(),
                resolved,
            },
        )
        .await?;
    Ok(private_response(Json(result).into_response()))
}

#[derive(Deserialize)]
struct ReviewerRequest {
    username: String,
}

async fn request_reviewer(
    State(state): State<RepositoryState>,
    Path(path): Path<PullPath>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let input = read_json::<ReviewerRequest>(request, MAX_BODY).await?;
    if input.username.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid username"));
    }
    Mutation::begin(&state, &headers, &path)
        .await?
        .execute(
            &state,
            &headers,
            ReviewChange::RequestReviewer(&input.username),
        )
        .await?;
    Ok(no_content())
}

async fn remove_reviewer(
    State(state): State<RepositoryState>,
    Path((owner, name, number, reviewer)): Path<(String, String, i64, i64)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    validate_reviewer_id(reviewer)?;
    Mutation::begin(&state, &headers, &(owner, name, number))
        .await?
        .execute(&state, &headers, ReviewChange::RemoveReviewer(reviewer))
        .await?;
    Ok(no_content())
}

#[derive(Deserialize)]
struct Decision {
    action: String,
    head_sha: Option<String>,
}

async fn decide(
    State(state): State<RepositoryState>,
    Path(path): Path<PullPath>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let input = read_json::<Decision>(request, MAX_BODY).await?;
    let verdict = match input.action.as_str() {
        "approve" => ReviewVerdict::Approve,
        "request_changes" => ReviewVerdict::RequestChanges,
        _ => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "action must be approve or request_changes",
            ));
        }
    };
    let change = Mutation::begin(&state, &headers, &path).await?;
    let head = change.head(&state).await?;
    change
        .execute(
            &state,
            &headers,
            ReviewChange::Decide {
                verdict,
                head: head.as_review_head(input.head_sha.as_deref()),
            },
        )
        .await?;
    Ok(no_content())
}

#[derive(Deserialize)]
struct Dismissal {
    reason: Option<String>,
}

async fn dismiss(
    State(state): State<RepositoryState>,
    Path((owner, name, number, reviewer)): Path<(String, String, i64, i64)>,
    request: Request,
) -> Result<Response, Response> {
    validate_reviewer_id(reviewer)?;
    let headers = request.headers().clone();
    let body = to_bytes(request.into_body(), MAX_BODY)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid review reason"))?;
    let input = if body.is_empty() {
        None
    } else {
        serde_json::from_slice::<Option<Dismissal>>(&body)
            .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON"))?
    };
    let change = Mutation::begin(&state, &headers, &(owner, name, number)).await?;
    let reason = input
        .as_ref()
        .and_then(|value| value.reason.as_deref())
        .unwrap_or_default()
        .trim();
    if reason.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid review reason"));
    }
    let default_reason;
    let reason = if reason.is_empty() {
        default_reason = format!("dismissed by {}", change.actor.username);
        default_reason.as_str()
    } else {
        reason
    };
    change
        .execute(&state, &headers, ReviewChange::Dismiss { reviewer, reason })
        .await?;
    Ok(no_content())
}

fn check_file_line(file: &str, line: i64) -> Result<(), Response> {
    if file.trim().is_empty() || file.contains('\0') || !(0..=MAX_LINE).contains(&line) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "valid file and line required",
        ));
    }
    Ok(())
}

fn validate_reviewer_id(reviewer: i64) -> Result<(), Response> {
    if reviewer <= 0 {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid user_id"));
    }
    Ok(())
}

fn review_error(error: PullRequestReviewError) -> Response {
    use PullRequestReviewError::*;
    match error {
        PullRequest(PullRequestError::NotFound) => pr_not_found(),
        PullRequest(PullRequestError::Changed) | HeadChanged => api_error(
            StatusCode::CONFLICT,
            "source commit changed; refresh the pull request before reviewing",
        ),
        PullRequest(PullRequestError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, "write access required")
        }
        PullRequest(PullRequestError::Unauthorized) => unauthorized(),
        PullRequest(PullRequestError::Archived) => {
            api_error(StatusCode::FORBIDDEN, "repository is archived")
        }
        PullRequest(PullRequestError::Maintenance(message)) => private_response(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "error": message })),
            )
                .into_response(),
        ),
        PullRequest(PullRequestError::InvalidState) => {
            api_error(StatusCode::CONFLICT, "pull request is not open")
        }
        PullRequest(PullRequestError::Unavailable(error)) | Unavailable(error) => {
            unavailable(error)
        }
        HeadMissing => api_error(StatusCode::CONFLICT, "source commit is unavailable"),
        ExpectedHeadRequired => api_error(
            StatusCode::BAD_REQUEST,
            "head_sha is required for a decision on this branch",
        ),
        UserNotFound => api_error(StatusCode::NOT_FOUND, "user not found"),
        ReviewerNotFound => api_error(StatusCode::NOT_FOUND, "reviewer not found on this PR"),
        ReviewerNotRequested => api_error(
            StatusCode::BAD_REQUEST,
            "no review was requested from this user",
        ),
    }
}

fn no_content() -> Response {
    private_response(StatusCode::NO_CONTENT.into_response())
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "unauthorized")
}

fn pr_not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "pull request not found")
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("pull request reviews unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "pull request reviews unavailable",
    )
}
