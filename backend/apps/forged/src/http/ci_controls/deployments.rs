use std::net::SocketAddr;

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, RawQuery, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, patch, post},
};
use forged_store::{
    CiEnvironment, CiEnvironmentConfig, CiRequestContext, Identity, NewCiDeployment,
    ReadableRepository,
};
use serde::{Deserialize, de::DeserializeOwned};

use super::super::{
    api_error, private_response, read_json as decode_json, repository::RepositoryState,
};
use super::pipelines::control_error;
use super::{authorize_admin, authorize_read, authorize_write, lock_write_policy};

const MAX_REQUEST_BYTES: usize = 25 << 20;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/environments",
            get(list_environments).post(upsert_environment),
        )
        .route(
            "/api/repos/{owner}/{name}/environments/{env}",
            delete(delete_environment),
        )
        .route(
            "/api/repos/{owner}/{name}/environments/{env}/deployments",
            post(create_deployment),
        )
        .route(
            "/api/repos/{owner}/{name}/deployments",
            get(list_deployments),
        )
        .route(
            "/api/repos/{owner}/{name}/deployments/{id}",
            patch(report_deployment),
        )
        .route(
            "/api/repos/{owner}/{name}/deployments/{id}/redeploy",
            post(redeploy),
        )
        .route(
            "/api/repos/{owner}/{name}/deployments/{id}/approve",
            post(approve_deployment),
        )
        .route(
            "/api/repos/{owner}/{name}/deployments/{id}/reject",
            post(reject_deployment),
        )
}

async fn list_environments(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = authorize_read(&state, &headers, &owner, &name).await?;
    let rows = state
        .store
        .ci_environments(repo.id, actor.id)
        .await
        .map_err(|error| store_error(error, "could not load environments"))?;
    Ok(private_response(Json(rows).into_response()))
}

async fn list_deployments(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor) = authorize_read(&state, &headers, &owner, &name).await?;
    let mut environment = None;
    let mut limit = None;
    let mut before = i64::MAX;
    for (key, value) in url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
    {
        match key.as_ref() {
            "env" => {
                environment.get_or_insert(value);
            }
            "before" => {
                before = value
                    .parse::<i64>()
                    .ok()
                    .filter(|id| *id > 0)
                    .ok_or_else(|| {
                        api_error(StatusCode::BAD_REQUEST, "invalid deployment cursor")
                    })?;
            }
            "limit" => {
                limit.get_or_insert(value);
            }
            _ => {}
        }
    }
    let rows = state
        .store
        .ci_deployments(
            repo.id,
            actor.id,
            environment.as_deref().unwrap_or_default(),
            before,
            limit
                .as_deref()
                .and_then(|limit| limit.parse().ok())
                .unwrap_or(50),
        )
        .await
        .map_err(|error| store_error(error, "could not load deployments"))?;
    Ok(private_response(Json(rows).into_response()))
}

#[derive(Default, Deserialize)]
struct EnvironmentRequest {
    name: Option<String>,
    url: Option<String>,
    description: Option<String>,
    require_approval: Option<bool>,
    branch_pattern: Option<String>,
}

async fn upsert_environment(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, previous_actor) = authorize_admin(&state, request.headers(), &owner, &name).await?;
    let metadata = ChangeMetadata::from_request(&request);
    let input: EnvironmentRequest = read_json(request).await?;
    let environment_name = input.name.as_deref().unwrap_or_default();
    if environment_name.is_empty() {
        return Err(api_error(StatusCode::BAD_REQUEST, "name required"));
    }
    let pattern = input.branch_pattern.as_deref().unwrap_or_default();
    if !CiEnvironment::valid_branch_pattern(pattern) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid environment branch pattern",
        ));
    }
    let (_policy, repo, actor) =
        guarded_repository(&state, &metadata.headers, &repo, previous_actor.id, true).await?;
    let environment = state
        .store
        .upsert_ci_environment(
            &repo,
            &metadata.for_actor(&actor),
            &CiEnvironmentConfig {
                name: environment_name,
                url: input.url.as_deref().unwrap_or_default(),
                description: input.description.as_deref().unwrap_or_default(),
                require_approval: input.require_approval.unwrap_or_default(),
                branch_pattern: pattern,
            },
        )
        .await
        .map_err(|error| control_error(error, "could not save environment"))?;
    Ok(private_response(Json(environment).into_response()))
}

async fn delete_environment(
    State(state): State<RepositoryState>,
    Path((owner, name, environment)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, previous_actor) = authorize_admin(&state, request.headers(), &owner, &name).await?;
    let metadata = ChangeMetadata::from_request(&request);
    let (_policy, repo, actor) =
        guarded_repository(&state, &metadata.headers, &repo, previous_actor.id, true).await?;
    let deleted = state
        .store
        .delete_ci_environment(&repo, &metadata.for_actor(&actor), &environment)
        .await
        .map_err(|error| control_error(error, "could not delete environment"))?;
    if !deleted {
        return Err(environment_not_found());
    }
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

#[derive(Default, Deserialize)]
struct DeploymentRequest {
    artifact_id: Option<i64>,
    rollback_of: Option<i64>,
    expected_latest_id: Option<i64>,
    commit_sha: Option<String>,
    branch: Option<String>,
    description: Option<String>,
    log_url: Option<String>,
    gitops_revision: Option<String>,
}

async fn create_deployment(
    State(state): State<RepositoryState>,
    Path((owner, name, env)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, previous_actor) = authorize_write(&state, request.headers(), &owner, &name).await?;
    let environment = state
        .store
        .ci_environment(repo.id, &env)
        .await
        .map_err(|error| store_error(error, "could not load environment"))?
        .ok_or_else(environment_not_found)?;
    let metadata = ChangeMetadata::from_request(&request);
    let input: DeploymentRequest = read_json(request).await?;
    let sha = input.commit_sha.unwrap_or_default();
    if sha.is_empty() {
        return Err(api_error(StatusCode::BAD_REQUEST, "commit_sha required"));
    }
    if input
        .gitops_revision
        .is_some_and(|revision| !revision.is_empty())
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "gitops_revision requires a mapped environment and a full Git commit SHA",
        ));
    }
    let build = if let Some(id) = input.artifact_id {
        if !repo.can_admin {
            return Err(api_error(StatusCode::FORBIDDEN, "admin only"));
        }
        Some(super::super::builds::verified(&state, repo.id, previous_actor.id, id, &sha).await?)
    } else {
        None
    };
    let reference = build
        .as_ref()
        .map(|b| b.artifact.git_ref.as_str())
        .or(input.branch.as_deref())
        .unwrap_or_default();
    if !environment.allows_branch(reference) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "branch is not allowed for this environment",
        ));
    }
    let (_policy, repo, actor) = guarded_repository(
        &state,
        &metadata.headers,
        &repo,
        previous_actor.id,
        build.is_some(),
    )
    .await?;
    let (repo, _location, sha) = if environment.branch_pattern.is_empty()
        || (build.is_some() && input.rollback_of.is_some())
    {
        (repo, None, sha)
    } else {
        let (repo, git) = state.open_authorized(repo, Some(actor.id), false).await?;
        let branch = reference.strip_prefix("refs/heads/").unwrap_or(reference);
        let qualified = format!("refs/heads/{branch}");
        let head = if qualified.contains('\0') {
            None
        } else {
            git.ref_object_id(&qualified)
                .await
                .map_err(|error| store_error(error, "could not verify deployment branch"))?
        };
        let head = head
            .filter(|head| head.eq_ignore_ascii_case(&sha))
            .ok_or_else(|| {
                api_error(
                    StatusCode::BAD_REQUEST,
                    "commit_sha must match the head of the protected deployment branch",
                )
            })?;
        // A symbolic reference redirects to a separately writable branch.
        if git
            .direct_ref_object_id(&qualified)
            .await
            .map_err(|error| store_error(error, "could not verify deployment branch"))?
            .as_ref()
            != Some(&head)
        {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "commit_sha must match the head of the protected deployment branch",
            ));
        }
        (repo, Some(git), head)
    };
    let created = state
        .store
        .create_ci_deployment(
            &repo,
            &metadata.for_actor(&actor),
            &NewCiDeployment {
                build: build.as_ref(),
                rollback_of: input.rollback_of,
                expected_latest: input.expected_latest_id,
                environment: &environment,
                reference,
                commit_sha: &sha,
                description: input.description.as_deref().unwrap_or_default(),
                log_url: input.log_url.as_deref().unwrap_or_default(),
            },
        )
        .await
        .map_err(|error| control_error(error, "could not create deployment"))?
        .ok_or_else(environment_not_found)?;
    Ok(private_response(
        (StatusCode::CREATED, Json(created)).into_response(),
    ))
}

#[derive(Deserialize)]
struct RedeployRequest {
    expected_latest_id: i64,
    expected_latest_state: String,
}

async fn redeploy(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, previous_actor) = authorize_admin(&state, request.headers(), &owner, &name).await?;
    let metadata = ChangeMetadata::from_request(&request);
    let input: RedeployRequest = decode_json(request, 4096).await?;
    if input.expected_latest_id <= 0
        || !matches!(
            input.expected_latest_state.as_str(),
            "success" | "failed" | "rejected"
        )
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "expected latest terminal deployment required",
        ));
    }
    let (_policy, repo, actor) =
        guarded_repository(&state, &metadata.headers, &repo, previous_actor.id, true).await?;
    let id = load_deployment_id(&state, repo.id, &id).await?;
    let (new_pipeline_id, deployment_id) = state
        .store
        .redeploy_ci_deployment(
            &repo,
            &metadata.for_actor(&actor),
            id,
            input.expected_latest_id,
            &input.expected_latest_state,
        )
        .await
        .map_err(|error| control_error(error, "could not redeploy"))?;
    Ok(private_response(Json(serde_json::json!({ "new_pipeline_id": new_pipeline_id, "deployment_id": deployment_id })).into_response()))
}

#[derive(Default, Deserialize)]
struct DeploymentStateRequest {
    artifact_sha256: Option<String>,
    state: Option<String>,
    log_url: Option<String>,
}

async fn report_deployment(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, previous_actor) = authorize_write(&state, request.headers(), &owner, &name).await?;
    let id = load_deployment_id(&state, repo.id, &id).await?;
    let metadata = ChangeMetadata::from_request(&request);
    let input: DeploymentStateRequest = read_json(request).await?;
    let status = input.state.as_deref().unwrap_or_default();
    if !matches!(status, "in_progress" | "success" | "failed") {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "state must be in_progress / success / failed",
        ));
    }
    let (_policy, repo, actor) =
        guarded_repository(&state, &metadata.headers, &repo, previous_actor.id, false).await?;
    let updated = state
        .store
        .report_ci_deployment(
            &repo,
            &metadata.for_actor(&actor),
            id,
            status,
            input.log_url.as_deref().unwrap_or_default(),
            input.artifact_sha256.as_deref(),
        )
        .await
        .map_err(|error| control_error(error, "could not update deployment"))?
        .ok_or_else(transition_conflict)?;
    Ok(private_response(Json(updated).into_response()))
}

async fn approve_deployment(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    resolve_approval(state, &owner, &name, &id, request, true).await
}

async fn reject_deployment(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    resolve_approval(state, &owner, &name, &id, request, false).await
}

async fn resolve_approval(
    state: RepositoryState,
    owner: &str,
    name: &str,
    id: &str,
    request: Request,
    approve: bool,
) -> Result<Response, Response> {
    let (repo, previous_actor) = authorize_admin(&state, request.headers(), owner, name).await?;
    let metadata = ChangeMetadata::from_request(&request);
    let (_policy, repo, actor) =
        guarded_repository(&state, &metadata.headers, &repo, previous_actor.id, true).await?;
    let id = load_deployment_id(&state, repo.id, id).await?;
    let updated = state
        .store
        .resolve_ci_deployment_approval(&repo, &metadata.for_actor(&actor), id, approve)
        .await
        .map_err(|error| control_error(error, "could not update deployment"))?
        .ok_or_else(transition_conflict)?;
    Ok(private_response(Json(updated).into_response()))
}

async fn guarded_repository(
    state: &RepositoryState,
    headers: &HeaderMap,
    previous: &ReadableRepository,
    actor_id: i64,
    admin: bool,
) -> Result<(forged_git::MergeQueueGuard, ReadableRepository, Identity), Response> {
    let policy = lock_write_policy(state, previous.id).await?;
    let (repo, actor) = if admin {
        authorize_admin(state, headers, &previous.namespace, &previous.name).await?
    } else {
        authorize_write(state, headers, &previous.namespace, &previous.name).await?
    };
    if repo.id != previous.id {
        return Err(api_error(StatusCode::CONFLICT, "repository moved"));
    }
    if actor.id != actor_id {
        return Err(api_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    Ok((policy, repo, actor))
}

async fn load_deployment_id(
    state: &RepositoryState,
    repo_id: i64,
    id: &str,
) -> Result<i64, Response> {
    let id = id
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid deployment id"))?;
    let exists = state
        .store
        .ci_deployment_exists(repo_id, id)
        .await
        .map_err(|error| store_error(error, "could not load deployment"))?;
    if !exists {
        return Err(api_error(StatusCode::NOT_FOUND, "deployment not found"));
    }
    Ok(id)
}

struct ChangeMetadata {
    headers: HeaderMap,
    ip: String,
}

impl ChangeMetadata {
    fn from_request(request: &Request) -> Self {
        Self {
            headers: request.headers().clone(),
            ip: request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(peer)| peer.ip().to_string())
                .unwrap_or_default(),
        }
    }

    fn for_actor<'a>(&'a self, actor: &'a Identity) -> CiRequestContext<'a> {
        CiRequestContext {
            actor,
            ip: &self.ip,
            user_agent: self
                .headers
                .get(header::USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default(),
        }
    }
}

async fn read_json<T: DeserializeOwned + Default>(request: Request) -> Result<T, Response> {
    decode_json::<Option<T>>(request, MAX_REQUEST_BYTES)
        .await
        .map(Option::unwrap_or_default)
}

fn store_error(error: impl std::fmt::Display, message: &'static str) -> Response {
    eprintln!("{message}: {error}");
    api_error(StatusCode::INTERNAL_SERVER_ERROR, message)
}

fn environment_not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "environment not found")
}

fn transition_conflict() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "deployment state does not allow this transition",
    )
}
