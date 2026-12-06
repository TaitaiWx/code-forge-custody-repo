use axum::{
    body::{Body, to_bytes},
    extract::{Path, Request, State},
    http::{HeaderValue, Method, header},
    response::Response,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::http::{issues, pull_requests, repository::RepositoryState};

use super::{Repository, RpcError, decode, failed, response_error};

#[derive(Deserialize)]
struct NewIssue {
    #[serde(flatten)]
    repository: Repository,
    title: String,
    #[serde(default)]
    description: String,
}

#[derive(Deserialize)]
struct NewPullRequest {
    #[serde(flatten)]
    issue: NewIssue,
    source_branch: String,
    target_branch: String,
}

#[derive(Deserialize)]
struct Comment {
    #[serde(flatten)]
    repository: Repository,
    number: i64,
    body: String,
}

#[derive(Deserialize)]
struct CreatedIssue {
    number: i64,
    title: String,
}

#[derive(Deserialize)]
struct CreatedPullRequest {
    #[serde(flatten)]
    issue: CreatedIssue,
    source_branch: String,
    target_branch: String,
}

#[derive(Deserialize)]
struct CreatedComment {
    id: i64,
}

pub(super) async fn execute(
    state: &RepositoryState,
    authorization: HeaderValue,
    name: &str,
    args: Value,
) -> Result<String, RpcError> {
    // Adapt only the documented tool fields. The REST handlers recheck the
    // credential, permission and current repository state before writing.
    let make_request = |body: Value| {
        let mut request = Request::new(Body::from(body.to_string()));
        *request.method_mut() = Method::POST;
        request
            .headers_mut()
            .insert(header::AUTHORIZATION, authorization.clone());
        request.headers_mut().insert(
            header::CONTENT_TYPE,
            HeaderValue::from_static("application/json"),
        );
        request
    };
    let state = State(state.clone());
    match name {
        "create_issue" => {
            let input: NewIssue = decode(args)?;
            let path = Path((input.repository.owner, input.repository.name));
            let request =
                make_request(json!({"title": input.title, "description": input.description}));
            let issue: CreatedIssue =
                created(issues::create_issue(state, path, request).await).await?;
            Ok(format!("Opened #{}: {}", issue.number, issue.title))
        }
        "open_pr" => {
            let input: NewPullRequest = decode(args)?;
            if input.source_branch.trim().is_empty() || input.target_branch.trim().is_empty() {
                return Err(RpcError::InvalidParams);
            }
            let path = Path((input.issue.repository.owner, input.issue.repository.name));
            let request = make_request(json!({
                "title": input.issue.title, "description": input.issue.description,
                "source_branch": input.source_branch, "target_branch": input.target_branch,
            }));
            let pr: CreatedPullRequest =
                created(pull_requests::create_request(state, path, request).await).await?;
            Ok(format!(
                "Opened PR #{}: {} ({} → {})",
                pr.issue.number, pr.issue.title, pr.source_branch, pr.target_branch
            ))
        }
        "comment_issue" | "comment_pr" => {
            let input: Comment = decode(args)?;
            if input.number <= 0 {
                return Err(RpcError::InvalidParams);
            }
            let request = make_request(json!({"body": input.body}));
            let Repository { owner, name: repo } = input.repository;
            let number = input.number;
            let (result, kind) = if name == "comment_issue" {
                (
                    issues::add_comment(state, Path((owner, repo, number.to_string())), request)
                        .await,
                    "issue",
                )
            } else {
                (
                    pull_requests::add_comment(state, Path((owner, repo, number)), request).await,
                    "PR",
                )
            };
            let comment: CreatedComment = created(result).await?;
            Ok(format!(
                "Comment posted on {kind} #{number} (id={})",
                comment.id
            ))
        }
        _ => Err(RpcError::InvalidParams),
    }
}

async fn created<T: DeserializeOwned>(result: Result<Response, Response>) -> Result<T, RpcError> {
    let response = match result {
        Ok(response) => response,
        Err(response) => return Err(response_error(response).await),
    };
    let body = to_bytes(response.into_body(), 2 * 1024 * 1024)
        .await
        .map_err(|_| failed("write completed but its response could not be read"))?;
    serde_json::from_slice(&body)
        .map_err(|_| failed("write completed but its response could not be decoded"))
}
