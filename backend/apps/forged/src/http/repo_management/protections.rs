use std::net::SocketAddr;

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{ConnectInfo, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use forged_git::{ReadRepository, RepositoryReadLock, lock_repository_for_read};
use forged_store::{
    BranchProtectionUpdate, CiRequestContext, Identity, PipelineControlError, ReadableRepository,
    SecretProtectionMode, TagProtectionAccess,
};
use serde::{Deserialize, de::DeserializeOwned};
use serde_json::json;

use super::super::{api_error, private_response};
use super::{
    RepositoryState, authorize_admin_read, authorize_admin_write, lock_write_policy, mutation_error,
};
use crate::git_access::LOCK_TIMEOUT;

const BRANCH_RULE_LIMIT: usize = 25 << 20;
const TAG_RULE_LIMIT: usize = 8 << 10;
const SECRET_SETTINGS_LIMIT: usize = 4 << 10;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route(
            "/api/repos/{owner}/{name}/protections",
            get(list_branch_rules).post(save_branch_rule),
        )
        .route(
            "/api/repos/{owner}/{name}/protections/{id}",
            delete(delete_branch_rule),
        )
        .route(
            "/api/repos/{owner}/{name}/tag-protections",
            get(list_tag_rules).post(save_tag_rule),
        )
        .route(
            "/api/repos/{owner}/{name}/tag-protections/{id}",
            delete(delete_tag_rule),
        )
        .route(
            "/api/repos/{owner}/{name}/secret-protection",
            get(secret_protection).put(configure_secret_protection),
        )
}

async fn list_branch_rules(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, _) = authorize_admin_read(&state, &headers, &owner, &name).await?;
    let rules = state
        .store
        .branch_protection_rules(repository.id)
        .await
        .map_err(|error| {
            policy_error(
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not load branch protections",
                error,
            )
        })?;
    Ok(private_response(Json(rules).into_response()))
}

#[derive(Default, Deserialize)]
struct BranchRuleRequest {
    pattern: Option<String>,
    require_pr: Option<bool>,
    block_force_push: Option<bool>,
    block_deletion: Option<bool>,
    require_codeowner_review: Option<bool>,
    required_approvals: Option<i64>,
}

async fn save_branch_rule(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repository, actor) =
        authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let metadata = AuditMetadata::from_request(&request);
    let input: BranchRuleRequest =
        read_settings(request, BRANCH_RULE_LIMIT, "invalid json").await?;
    let pattern = input
        .pattern
        .filter(|pattern| !pattern.is_empty())
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "pattern required"))?;
    let approvals = input.required_approvals.unwrap_or_default();
    if !(0..=100).contains(&approvals) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "required_approvals must be between 0 and 100",
        ));
    }
    let rule = BranchProtectionUpdate {
        pattern,
        require_pr: input.require_pr.unwrap_or_default() || approvals > 0,
        block_force_push: input.block_force_push.unwrap_or_default(),
        block_deletion: input.block_deletion.unwrap_or_default(),
        require_codeowner_review: input.require_codeowner_review,
        required_approvals: input.required_approvals,
    };
    let _policy = lock_write_policy(&state, repository.id).await?;
    let hook_requirement = if rule.require_pr || rule.require_codeowner_review == Some(true) {
        Some("pull request protection requires the Forge-managed pre-receive hook")
    } else if rule.block_force_push || rule.block_deletion {
        Some("branch protection requires the Forge-managed pre-receive hook")
    } else {
        None
    };
    let _git = if let Some(message) = hook_requirement {
        let location = lock_location(&state, repository.id).await?;
        Some(verify_receive_hooks(location, &repository, message).await?)
    } else {
        None
    };
    let id = state
        .store
        .save_branch_protection(&repository, &metadata.for_actor(&actor), rule)
        .await
        .map_err(|error| {
            policy_write_error(
                error,
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not save branch protection",
            )
        })?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))).into_response())
}

async fn delete_branch_rule(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<StatusCode, Response> {
    let (repository, actor) =
        authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let id = id
        .parse::<i64>()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    let metadata = AuditMetadata::from_request(&request);
    let _policy = lock_write_policy(&state, repository.id).await?;
    let deleted = state
        .store
        .delete_branch_protection(&repository, &metadata.for_actor(&actor), id)
        .await
        .map_err(|error| {
            policy_write_error(
                error,
                StatusCode::INTERNAL_SERVER_ERROR,
                "could not remove branch protection",
            )
        })?;
    if !deleted {
        return Err(api_error(StatusCode::NOT_FOUND, "not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn list_tag_rules(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, _) = authorize_admin_read(&state, &headers, &owner, &name).await?;
    let rules = state
        .store
        .tag_protection_rules(repository.id)
        .await
        .map_err(|error| {
            policy_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not read tag protection",
                error,
            )
        })?;
    Ok(private_response(Json(rules).into_response()))
}

#[derive(Default, Deserialize)]
struct TagRuleRequest {
    pattern: Option<String>,
    allowed_to_create: Option<String>,
}

async fn save_tag_rule(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repository, actor) =
        authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let metadata = AuditMetadata::from_request(&request);
    let input: TagRuleRequest = read_settings(request, TAG_RULE_LIMIT, "invalid tag rule").await?;
    let _policy = lock_write_policy(&state, repository.id).await?;
    let location = lock_location(&state, repository.id).await?;
    let pattern = input
        .pattern
        .as_deref()
        .filter(|value| valid_tag_pattern(value))
        .ok_or_else(|| {
            api_error(
                StatusCode::BAD_REQUEST,
                "pattern must be a valid tag name or a tag pattern using *",
            )
        })?;
    let access = input
        .allowed_to_create
        .as_deref()
        .and_then(TagProtectionAccess::parse)
        .ok_or_else(|| {
            api_error(
                StatusCode::BAD_REQUEST,
                "allowed_to_create must be administrators, writers, or nobody",
            )
        })?;
    let _git = verify_receive_hooks(
        location,
        &repository,
        "tag protection requires the Forge-managed pre-receive hook",
    )
    .await?;
    let id = state
        .store
        .save_tag_protection(&repository, &metadata.for_actor(&actor), pattern, access)
        .await
        .map_err(|error| {
            policy_write_error(
                error,
                StatusCode::SERVICE_UNAVAILABLE,
                "could not save tag rule",
            )
        })?;
    Ok((StatusCode::CREATED, Json(json!({ "id": id }))).into_response())
}

fn valid_tag_pattern(pattern: &str) -> bool {
    // Validate as a full tag ref with each `*` treated as a literal character.
    !pattern.starts_with('-')
        && !pattern.ends_with('.')
        && !pattern.contains("..")
        && !pattern.contains("@{")
        && !pattern
            .bytes()
            .any(|byte| byte.is_ascii_control() || b" ~^:?[\\".contains(&byte))
        && pattern.split('/').all(|part| {
            !part.is_empty() && part != "@" && !part.starts_with('.') && !part.ends_with(".lock")
        })
}

async fn delete_tag_rule(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<StatusCode, Response> {
    let (repository, actor) =
        authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let id = id
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid tag rule id"))?;
    let metadata = AuditMetadata::from_request(&request);
    let _policy = lock_write_policy(&state, repository.id).await?;
    let _location = lock_location(&state, repository.id).await?;
    let deleted = state
        .store
        .delete_tag_protection(&repository, &metadata.for_actor(&actor), id)
        .await
        .map_err(|error| {
            policy_write_error(
                error,
                StatusCode::SERVICE_UNAVAILABLE,
                "could not remove tag rule",
            )
        })?;
    if !deleted {
        return Err(api_error(StatusCode::NOT_FOUND, "tag rule not found"));
    }
    Ok(StatusCode::NO_CONTENT)
}

async fn secret_protection(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repository, _) = authorize_admin_read(&state, &headers, &owner, &name).await?;
    let report = state
        .store
        .repository_secret_protection_report(repository.id)
        .await
        .map_err(|error| {
            policy_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not load secret protection",
                error,
            )
        })?;
    Ok(private_response(Json(report).into_response()))
}

#[derive(Default, Deserialize)]
struct SecretProtectionRequest {
    mode: Option<String>,
}

async fn configure_secret_protection(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repository, actor) =
        authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let metadata = AuditMetadata::from_request(&request);
    let input: SecretProtectionRequest = read_settings(
        request,
        SECRET_SETTINGS_LIMIT,
        "invalid secret protection settings",
    )
    .await?;
    let mode =
        SecretProtectionMode::parse(input.mode.as_deref().unwrap_or_default()).map_err(|_| {
            api_error(
                StatusCode::BAD_REQUEST,
                "mode must be disabled, monitor, or block",
            )
        })?;
    let _policy = lock_write_policy(&state, repository.id).await?;
    let location = lock_location(&state, repository.id).await?;
    let _git = if mode != SecretProtectionMode::Disabled {
        Some(
            verify_receive_hooks(
                location,
                &repository,
                "secret protection requires the Forge-managed pre-receive hook",
            )
            .await?,
        )
    } else {
        None
    };
    let updated = state
        .store
        .save_repository_secret_protection(&repository, &metadata.for_actor(&actor), mode)
        .await
        .map_err(|error| {
            policy_write_error(
                error,
                StatusCode::SERVICE_UNAVAILABLE,
                "could not update secret protection",
            )
        })?;
    Ok(private_response(Json(updated).into_response()))
}

async fn read_settings<T: DeserializeOwned + Default>(
    request: Request,
    limit: usize,
    error: &'static str,
) -> Result<T, Response> {
    let invalid = || api_error(StatusCode::BAD_REQUEST, error);
    let body = to_bytes(request.into_body(), limit)
        .await
        .map_err(|_| invalid())?;
    // Serde also supports positional arrays for structs. The API accepts JSON objects and null.
    let first = body
        .iter()
        .copied()
        .find(|byte| !byte.is_ascii_whitespace());
    if !matches!(first, Some(b'{' | b'n')) {
        return Err(invalid());
    }
    serde_json::from_slice::<Option<T>>(&body)
        .map(Option::unwrap_or_default)
        .map_err(|_| invalid())
}

async fn lock_location(
    state: &RepositoryState,
    repo_id: i64,
) -> Result<RepositoryReadLock, Response> {
    lock_repository_for_read(state.repositories(), repo_id, LOCK_TIMEOUT)
        .await
        .map_err(|error| {
            policy_error(
                StatusCode::CONFLICT,
                "repository location is busy; retry shortly",
                error,
            )
        })
}

async fn verify_receive_hooks(
    lock: RepositoryReadLock,
    repository: &ReadableRepository,
    message: &'static str,
) -> Result<ReadRepository, Response> {
    let git = lock
        .open(&repository.namespace, &repository.name)
        .await
        .map_err(|error| policy_error(StatusCode::CONFLICT, message, error))?
        .ok_or_else(|| api_error(StatusCode::CONFLICT, message))?;
    git.check_receive_hooks()
        .await
        .map_err(|error| policy_error(StatusCode::CONFLICT, message, error))?;
    Ok(git)
}

fn policy_write_error(
    error: PipelineControlError,
    status: StatusCode,
    message: &'static str,
) -> Response {
    match error {
        PipelineControlError::Unavailable(error) => policy_error(status, message, error),
        error => mutation_error(error),
    }
}

fn policy_error(status: StatusCode, message: &'static str, error: anyhow::Error) -> Response {
    eprintln!("{message}: {error:#}");
    api_error(status, message)
}

pub(super) struct AuditMetadata {
    ip: String,
    user_agent: String,
}

impl AuditMetadata {
    pub(super) fn from_request(request: &Request) -> Self {
        Self {
            ip: request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(peer)| peer.ip().to_string())
                .unwrap_or_default(),
            user_agent: request
                .headers()
                .get(header::USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
        }
    }

    pub(super) fn for_actor<'a>(&'a self, actor: &'a Identity) -> CiRequestContext<'a> {
        CiRequestContext {
            actor,
            ip: &self.ip,
            user_agent: &self.user_agent,
        }
    }
}
