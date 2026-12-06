use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use forged_git::{PublicationError, SuggestionError, SuggestionRequest};
use forged_store::{ReviewSuggestionError, SecretProtectionMode, SuggestionPublication};
use serde::Serialize;

use crate::git_access::LOCK_TIMEOUT;

use super::super::{
    api_error,
    git_changes::{
        branch_write_error, check_storage, reconcile_candidate_storage, require_clean_scan,
    },
    private_response,
};
use super::{
    RepositoryState,
    lifecycle::{Mutation, lock_queue, resolve},
    load_from,
    merge::Audit,
    mutation_error,
    queue::target_is_advertised_default,
    unavailable,
};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/prs/{number}/reviews/{id}/apply",
            post(apply),
        )
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/reviews/{id}/apply",
            post(apply),
        )
}

#[derive(Serialize)]
struct Applied<'a> {
    applied: bool,
    commit_sha: &'a str,
    file: &'a str,
    line: i64,
}

async fn apply(
    State(state): State<RepositoryState>,
    Path((owner, name, number, id)): Path<(String, String, i64, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let audit = Audit::from_request(&request);
    if number <= 0 || id <= 0 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid pull request or comment id",
        ));
    }
    let tasks = state.uploads.clone().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "suggestion writes unavailable",
        )
    })?;
    tasks
        .spawn(async move {
            let mutation = Mutation::authorize(&state, &headers, &owner, &name).await?;
            apply_detached(&state, mutation, number, id, audit).await
        })
        .await
        .map_err(|error| unavailable(error.into()))?
}

async fn apply_detached(
    state: &RepositoryState,
    mutation: Mutation<'_>,
    number: i64,
    id: i64,
    audit: Audit,
) -> Result<Response, Response> {
    let _queue = lock_queue(state, mutation.repository.id).await?;
    let (repo, git) = state
        .open_authorized(mutation.repository, Some(mutation.actor.id), false)
        .await?;
    if !repo.can_write || repo.is_archived {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "repository write access required",
        ));
    }
    let pull = load_from(state, repo.id, number).await?;
    if pull.source_repo_id.is_some() || pull.source_branch.starts_with("refs/") {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "apply suggestions on the source branch of the fork",
        ));
    }
    let comment = state
        .store
        .review_suggestion(repo.id, pull.id, id)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "review comment not found on this PR"))?;
    if comment.file.is_empty() || comment.line <= 0 || comment.side == "old" {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "review suggestion requires a file and line on the source side",
        ));
    }
    let replacement = parse_suggestion(&comment.body)
        .filter(|text| !text.contains('\0'))
        .ok_or_else(|| {
            api_error(
                StatusCode::BAD_REQUEST,
                "comment has no valid suggestion block",
            )
        })?;

    let approval_root = state
        .store
        .push_approval_root(repo.id)
        .await
        .map_err(unavailable)?;
    let _approval = if let Some(root) = approval_root {
        Some(
            forged_git::lock_repository_approval_policy(state.repositories(), root, LOCK_TIMEOUT)
                .await
                .map_err(unavailable)?,
        )
    } else {
        None
    };
    let advertised_default = target_is_advertised_default(&git, &pull.source_branch)
        .await
        .map_err(unavailable)?;
    let before = resolve(&git, &pull.source_branch).await?;
    let message = format!(
        "Apply suggestion from {} (PR #{number})\n\nCo-authored-by: {} <{}@users.noreply.{}>",
        comment.author, comment.author, comment.author, repo.namespace,
    );
    let actor = &mutation.actor;
    let mut candidate = git
        .prepare_review_suggestion(SuggestionRequest {
            before: &before,
            path: &comment.file,
            line: comment.line,
            replacement,
            reviewed_head: comment.reviewed_head.as_deref(),
            author_name: &actor.username,
            author_email: &actor.email,
            message: &message,
        })
        .await
        .map_err(prepare_error)?;
    let secret_mode = state
        .store
        .repo_secret_protection(repo.id)
        .await
        .map_err(unavailable)?;
    if secret_mode != SecretProtectionMode::Disabled {
        require_clean_scan(
            state,
            repo.id,
            &actor.username,
            secret_mode,
            candidate.scan_content(),
        )
        .await
        .map_err(|response| {
            if response.status() == StatusCode::FORBIDDEN {
                api_error(
                    StatusCode::FORBIDDEN,
                    "secret protection blocked the suggestion",
                )
            } else {
                response
            }
        })?;
    }
    let storage = check_storage(state, repo.id, git.as_ref()).await?;
    let commit = candidate.oid().to_owned();
    let outcome = async {
        let executable = std::env::current_exe()
            .context("find the Git journal hook")
            .map_err(unavailable)?;
        let reservation = state
            .store
            .reserve_review_suggestion(
                &repo,
                mutation.credential,
                &audit.context(actor),
                SuggestionPublication {
                    pull: &pull,
                    comment: &comment,
                    advertised_default,
                    approval_root,
                    commit: &commit,
                    secret_mode,
                    storage,
                },
            )
            .await
            .map_err(reservation_error)?;
        candidate.promote().await.map_err(unavailable)?;
        git.publish_branch_update(
            &executable,
            &actor.username,
            &pull.source_branch,
            &before,
            &commit,
        )
        .await
        .map_err(publication_error)?;
        // The receipt confirms the edit. A failed audit commit must not
        // tell the caller to apply the suggestion again.
        if let Err(error) = reservation.finish().await {
            eprintln!(
                "suggestion {id} applied as {commit} in repository {} but its audit was not confirmed: {error:#}",
                repo.id
            );
        }
        Ok(private_response(
            Json(Applied {
                applied: true,
                commit_sha: &commit,
                file: &comment.file,
                line: comment.line,
            })
            .into_response(),
        ))
    }
    .await;
    drop(candidate);
    reconcile_candidate_storage(state, repo.id, git.as_ref(), storage).await;
    outcome
}

fn parse_suggestion(body: &str) -> Option<&str> {
    let (_, block) = body.split_once("```suggestion")?;
    let block = block.strip_prefix('\n').unwrap_or(block);
    let (replacement, _) = block.split_once("```")?;
    Some(replacement.strip_suffix('\n').unwrap_or(replacement))
}

fn reservation_error(error: ReviewSuggestionError) -> Response {
    match error {
        ReviewSuggestionError::PullRequest(error) => mutation_error(error),
        ReviewSuggestionError::Forbidden => {
            api_error(StatusCode::FORBIDDEN, "repository write access required")
        }
        ReviewSuggestionError::SourceChanged => {
            api_error(StatusCode::CONFLICT, "suggestion changed; reload and retry")
        }
        ReviewSuggestionError::Branch(error) => branch_write_error(error),
        ReviewSuggestionError::Unavailable(error) => unavailable(error),
    }
}

fn prepare_error(error: anyhow::Error) -> Response {
    use SuggestionError::*;
    match error.downcast_ref::<SuggestionError>() {
        Some(InvalidPath | FileUnavailable | NotText | LineOutOfRange) => api_error(
            StatusCode::BAD_REQUEST,
            "suggestion needs a valid source file and line",
        ),
        Some(StaleReview) => api_error(
            StatusCode::CONFLICT,
            "the reviewed file changed; refresh the review",
        ),
        Some(Limit) => api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "suggestion exceeds processing limits",
        ),
        Some(Busy) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "repository edit capacity is in use",
        ),
        None => unavailable(error),
    }
}

fn publication_error(error: anyhow::Error) -> Response {
    match error.downcast_ref::<PublicationError>() {
        Some(PublicationError::NotFastForward | PublicationError::RefChanged) => api_error(
            StatusCode::CONFLICT,
            "source branch changed; reload and retry",
        ),
        Some(PublicationError::OutcomeUnknown { .. }) => {
            eprintln!("suggestion publication is pending: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "suggestion outcome is pending journal recovery",
            )
        }
        _ => unavailable(error),
    }
}
