use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use forged_store::{Identity, PipelineControlError, ReadableRepository};
use serde::Deserialize;
use serde_json::json;

use super::{authorize_write, lock_write_policy};
use crate::{
    http::{RepositoryState, api_error, private_response, read_json},
    push_ci::{RetryWorkflowPlan, plan_manual_dispatch, plan_workflow_retry},
};

const DISPATCH_BODY_LIMIT: usize = 64 * 1024;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/cancel",
            post(cancel),
        )
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/retry",
            post(retry),
        )
        .route(
            "/api/repos/{owner}/{name}/pipelines/dispatch",
            post(dispatch),
        )
        .route(
            "/api/repos/{owner}/{name}/pipelines/{id}/jobs/{job_id}/trigger",
            post(trigger_job),
        )
}

async fn cancel(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_policy, repository, actor) =
        authorize_with_policy(&state, &headers, &owner, &name).await?;
    let pipeline_id = positive_id(&id, "invalid pipeline id")?;
    state
        .store
        .cancel_repository_pipeline(&repository, &actor, pipeline_id)
        .await
        .map_err(|error| control_error(error, "could not cancel pipeline"))?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn retry(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_policy, repository, actor) =
        authorize_with_policy(&state, &headers, &owner, &name).await?;
    let pipeline_id = positive_id(&id, "invalid pipeline id")?;
    let source = state
        .store
        .pipeline_retry_source(&repository, &actor, pipeline_id)
        .await
        .map_err(|error| control_error(error, "could not load pipeline"))?;
    let (repository, git) = state
        .open_authorized(repository, Some(actor.id), false)
        .await?;
    let jobs = match plan_workflow_retry(&git, &source.commit_sha, &source.workflow)
        .await
        .map_err(git_error)?
    {
        RetryWorkflowPlan::Ready(jobs) => jobs,
        RetryWorkflowPlan::Invalid => {
            return Err(api_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the original workflow cannot be planned; fix the workflow and dispatch from a new commit",
            ));
        }
        RetryWorkflowPlan::Missing => {
            return Err(api_error(
                StatusCode::UNPROCESSABLE_ENTITY,
                "the original workflow is unavailable at the recorded commit",
            ));
        }
    };
    let (repository, actor) =
        reauthorize(&state, &headers, &owner, &name, &repository, &actor).await?;
    let new_pipeline_id = state
        .store
        .retry_repository_pipeline(&repository, &actor, pipeline_id, &source, &jobs)
        .await
        .map_err(|error| control_error(error, "could not retry pipeline"))?;
    Ok(private_response(
        Json(json!({ "new_pipeline_id": new_pipeline_id })).into_response(),
    ))
}

#[derive(Deserialize)]
struct DispatchRequest {
    branch: Option<String>,
}

async fn dispatch(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repository, actor) = authorize_write(&state, &headers, &owner, &name).await?;
    let request: Option<DispatchRequest> = read_json(request, DISPATCH_BODY_LIMIT)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid json"))?;
    let _policy = lock_write_policy(&state, repository.id).await?;
    let (repository, actor) =
        reauthorize(&state, &headers, &owner, &name, &repository, &actor).await?;
    let (repository, git) = state
        .open_authorized(repository, Some(actor.id), false)
        .await?;
    let branch = request
        .as_ref()
        .and_then(|request| request.branch.as_deref())
        .map(str::trim)
        .filter(|branch| !branch.is_empty())
        .unwrap_or(&repository.default_branch)
        .to_owned();
    let reference = format!("refs/heads/{branch}");
    // Resolve the fully qualified branch, then prove it owns that exact object.
    // This excludes tags, revision expressions and symbolic redirects.
    let commit = git
        .resolve_commit(&reference)
        .await
        .map_err(git_error)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "branch not found"))?;
    let direct = git
        .direct_ref_object_id(&reference)
        .await
        .map_err(git_error)?;
    if direct.as_deref() != Some(commit.as_str()) {
        return Err(api_error(StatusCode::NOT_FOUND, "branch not found"));
    }
    let workflows = plan_manual_dispatch(&git, &commit)
        .await
        .map_err(git_error)?;
    if workflows.is_empty() {
        return Err(api_error(
            StatusCode::NOT_FOUND,
            "no workflow file found at this commit",
        ));
    }
    let direct = git
        .direct_ref_object_id(&reference)
        .await
        .map_err(git_error)?;
    if direct.as_deref() != Some(commit.as_str()) {
        return Err(api_error(StatusCode::CONFLICT, "branch changed"));
    }
    let (repository, actor) =
        reauthorize(&state, &headers, &owner, &name, &repository, &actor).await?;
    let pipeline_id = state
        .store
        .dispatch_repository_workflows(&repository, &actor, &branch, &commit, &workflows)
        .await
        .map_err(|error| control_error(error, "could not dispatch workflows"))?;
    Ok(private_response(
        Json(json!({ "pipeline_id": pipeline_id })).into_response(),
    ))
}

async fn trigger_job(
    State(state): State<RepositoryState>,
    Path((owner, name, id, job)): Path<(String, String, String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (_policy, repository, actor) =
        authorize_with_policy(&state, &headers, &owner, &name).await?;
    let pipeline_id = positive_id(&id, "invalid pipeline id")?;
    let job_id = positive_id(&job, "invalid job id")?;
    state
        .store
        .trigger_repository_manual_job(&repository, &actor, pipeline_id, job_id)
        .await
        .map_err(|error| control_error(error, "could not trigger job"))?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn authorize_with_policy(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(forged_git::MergeQueueGuard, ReadableRepository, Identity), Response> {
    let (repository, actor) = authorize_write(state, headers, owner, name).await?;
    let policy = lock_write_policy(state, repository.id).await?;
    let (repository, actor) = reauthorize(state, headers, owner, name, &repository, &actor).await?;
    Ok((policy, repository, actor))
}

async fn reauthorize(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    repository: &ReadableRepository,
    actor: &Identity,
) -> Result<(ReadableRepository, Identity), Response> {
    let (current, identity) = authorize_write(state, headers, owner, name).await?;
    if (current.id, &current.namespace, &current.name)
        != (repository.id, &repository.namespace, &repository.name)
    {
        return Err(api_error(StatusCode::CONFLICT, "repository moved"));
    }
    if current.default_branch != repository.default_branch {
        return Err(api_error(StatusCode::CONFLICT, "default branch changed"));
    }
    if identity.id != actor.id || identity.username != actor.username {
        return Err(api_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    Ok((current, identity))
}

fn positive_id(value: &str, message: &'static str) -> Result<i64, Response> {
    value
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, message))
}

pub(super) fn control_error(error: PipelineControlError, operation: &'static str) -> Response {
    use PipelineControlError::*;

    match error {
        RepositoryNotFound => api_error(StatusCode::NOT_FOUND, "repo not found"),
        RepositoryChanged => api_error(StatusCode::CONFLICT, "repository changed"),
        Forbidden => api_error(StatusCode::FORBIDDEN, "write access required"),
        Maintenance(message) => private_response(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(json!({ "error": message })),
            )
                .into_response(),
        ),
        PipelineNotFound => api_error(StatusCode::NOT_FOUND, "pipeline not found"),
        PipelineChanged => api_error(StatusCode::CONFLICT, "pipeline changed"),
        EnvironmentBusy => api_error(
            StatusCode::CONFLICT,
            "environment already has an active deployment",
        ),
        DeploymentChanged => api_error(StatusCode::CONFLICT, "latest deployment changed"),
        RedeployUnsupported => api_error(
            StatusCode::UNPROCESSABLE_ENTITY,
            "redeployment requires a successful independent deployment job",
        ),
        ProtectedTag => api_error(
            StatusCode::FORBIDDEN,
            "protected tag requires an authorized publisher",
        ),
        TagPolicyUnavailable(error) => {
            eprintln!("could not check tag protection: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not check tag protection",
            )
        }
        MergeQueueRetry => api_error(
            StatusCode::CONFLICT,
            "requeue the pull request to run merge queue checks again",
        ),
        JobNotFound => api_error(StatusCode::NOT_FOUND, "job not found"),
        JobNotManual => api_error(
            StatusCode::CONFLICT,
            "job is not in manual_pending state (already triggered, running, or finished)",
        ),
        Unavailable(error) => {
            eprintln!("{operation}: {error:#}");
            api_error(StatusCode::INTERNAL_SERVER_ERROR, operation)
        }
    }
}

fn git_error(error: anyhow::Error) -> Response {
    eprintln!("could not read CI workflow source: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "could not read CI workflow source",
    )
}
