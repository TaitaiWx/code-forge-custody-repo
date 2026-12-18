use std::net::SocketAddr;

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use forged_git::{
    ForkSnapshot, ReadRepository, fork_snapshot_branch, scan_push_secrets, valid_branch_name,
};
use forged_store::{
    CiRequestContext, CrossForkChange, CrossForkError, CrossForkSnapshot, Identity, NewPullRequest,
    PullRequest, ReadableRepository, SecretProtectionMode,
};
use serde::Deserialize;

use crate::repository_storage::repository_bytes;

use super::super::{api_error, private_response, read_json};
use super::{
    RepositoryState,
    codeowners::automatic_reviewers,
    lifecycle::{Mutation, lock_queue, resolve},
    load_from, mutation_error, unavailable,
};

const MAX_BODY: usize = 256 * 1024;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/cross-fork-prs", post(create))
        .route(
            "/api/repos/{owner}/{name}/pulls/{number}/refresh-fork",
            post(refresh),
        )
        .route(
            "/api/repos/{owner}/{name}/prs/{number}/refresh-fork",
            post(refresh),
        )
}

pub(super) async fn can_refresh(
    state: &RepositoryState,
    target: &ReadableRepository,
    pr: &PullRequest,
    actor_id: i64,
) -> bool {
    if target.is_archived || pr.state != "open" || actor_id <= 0 {
        return false;
    }
    let Some(id) = pr.source_repo_id.filter(|id| *id != target.id) else {
        return false;
    };
    if fork_snapshot_branch(&pr.source_branch, id).is_none() {
        return false;
    }
    let Ok(source) = lookup_source_id(state, id, actor_id).await else {
        return false;
    };
    source.can_write && permits_audience(target, &source)
}

#[derive(Deserialize)]
struct CreateInput {
    title: String,
    #[serde(default)]
    description: String,
    source_owner: String,
    source_name: String,
    source_branch: String,
    #[serde(default)]
    target_branch: String,
}

struct Audit {
    ip: String,
    agent: String,
}

impl Audit {
    fn from_request(request: &Request) -> Self {
        Self {
            ip: request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(peer)| peer.ip().to_canonical().to_string())
                .unwrap_or_default(),
            agent: request
                .headers()
                .get(header::USER_AGENT)
                .and_then(|val| val.to_str().ok())
                .unwrap_or_default()
                .chars()
                .filter(|ch| !ch.is_control())
                .take(1024)
                .collect(),
        }
    }

    fn context<'a>(&'a self, actor: &'a Identity) -> CiRequestContext<'a> {
        CiRequestContext {
            actor,
            ip: &self.ip,
            user_agent: &self.agent,
        }
    }
}

async fn create(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let audit = Audit::from_request(&request);
    let input = read_json::<CreateInput>(request, MAX_BODY).await?;
    if input.title.trim().is_empty()
        || input.title.contains('\0')
        || input.description.contains('\0')
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "valid title and description required",
        ));
    }
    let tasks = state.uploads.clone().ok_or_else(snapshot_unavailable)?;
    tasks
        .spawn(async move { create_detached(&state, &headers, &owner, &name, input, audit).await })
        .await
        .map_err(|error| unavailable(error.into()))?
}

async fn create_detached(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    input: CreateInput,
    audit: Audit,
) -> Result<Response, Response> {
    let mut mutation = Mutation::authorize(state, headers, owner, name).await?;
    let source = state
        .lookup(
            &input.source_owner,
            &input.source_name,
            Some(mutation.actor.id),
            false,
        )
        .await?;
    let _queues = lock_repositories(state, mutation.repository.id, source.id).await?;
    let (target, target_git) = state
        .open_authorized(mutation.repository, Some(mutation.actor.id), false)
        .await?;
    mutation.repository = target;
    let (source, source_git) = state
        .open_authorized(source, Some(mutation.actor.id), false)
        .await?;
    verify_access(state, &mutation.repository, &source, false).await?;

    let source_branch = short_branch(&input.source_branch);
    let target_branch = if input.target_branch.is_empty() {
        &mutation.repository.default_branch
    } else {
        short_branch(&input.target_branch)
    };
    let target_tip = resolve(&target_git, target_branch).await?;
    let prepared = prepare(
        state,
        &mutation,
        &target_git,
        &source_git,
        source_branch,
        &target_tip,
    )
    .await?;
    let reservation = state
        .store
        .reserve_cross_fork_pull_request(
            &mutation.repository,
            &source,
            &audit.context(&mutation.actor),
            mutation.credential,
            prepared.data(source_branch),
            CrossForkChange::Create(NewPullRequest {
                title: &input.title,
                description: &input.description,
                source_branch: prepared.fork.reference(),
                target_branch,
                is_draft: false,
            }),
        )
        .await
        .map_err(fork_error)?;
    prepared
        .fork
        .publish(&target_git, &source_git, target_branch)
        .await
        .map_err(git_error)?;
    let pr = reservation.finish().await.map_err(unavailable)?;
    crate::http::ai::schedule_review(state, headers, owner, name, &pr);
    Ok(private_response(
        (
            StatusCode::CREATED,
            Json(serde_json::json!({
                "id": pr.id, "number": pr.number, "head_ref": pr.source_branch,
                "source_repo": {"id": source.id, "owner": source.namespace, "name": source.name},
            })),
        )
            .into_response(),
    ))
}

async fn refresh(
    State(state): State<RepositoryState>,
    Path((owner, name, number)): Path<(String, String, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let audit = Audit::from_request(&request);
    let tasks = state.uploads.clone().ok_or_else(snapshot_unavailable)?;
    tasks
        .spawn(
            async move { refresh_detached(&state, &headers, &owner, &name, number, audit).await },
        )
        .await
        .map_err(|error| unavailable(error.into()))?
}

async fn refresh_detached(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    number: i64,
    audit: Audit,
) -> Result<Response, Response> {
    let mut mutation = Mutation::authorize(state, headers, owner, name).await?;
    let initial = load_from(state, mutation.repository.id, number).await?;
    let source_id = initial
        .source_repo_id
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "pull request has no fork source"))?;
    let source = lookup_source_id(state, source_id, mutation.actor.id).await?;
    let _queues = lock_repositories(state, mutation.repository.id, source.id).await?;
    let (target, target_git) = state
        .open_authorized(mutation.repository, Some(mutation.actor.id), false)
        .await?;
    mutation.repository = target;
    let (source, source_git) = state
        .open_authorized(source, Some(mutation.actor.id), false)
        .await?;
    let pr = load_from(state, mutation.repository.id, number).await?;
    if pr.source_repo_id != Some(source.id) || pr.state != "open" {
        return Err(fork_error(CrossForkError::Changed));
    }
    verify_access(state, &mutation.repository, &source, true).await?;
    let source_branch = fork_snapshot_branch(&pr.source_branch, source.id).ok_or_else(|| {
        api_error(
            StatusCode::CONFLICT,
            "fork snapshot does not identify a source branch",
        )
    })?;
    let target_branch = &pr.target_branch;
    let target_tip = resolve(&target_git, target_branch).await?;
    let head = resolve(&source_git, source_branch).await?;
    if target_git
        .resolve_pull_request_head(&pr.source_branch, pr.source_repo_id)
        .await
        .map_err(git_error)?
        .as_deref()
        == Some(head.as_str())
    {
        return Ok(private_response(
            Json(serde_json::json!({"head_sha": head})).into_response(),
        ));
    }
    let prepared = prepare(
        state,
        &mutation,
        &target_git,
        &source_git,
        source_branch,
        &target_tip,
    )
    .await?;
    let reservation = state
        .store
        .reserve_cross_fork_pull_request(
            &mutation.repository,
            &source,
            &audit.context(&mutation.actor),
            mutation.credential,
            prepared.data(source_branch),
            CrossForkChange::Refresh(&pr),
        )
        .await
        .map_err(fork_error)?;
    prepared
        .fork
        .publish(&target_git, &source_git, target_branch)
        .await
        .map_err(git_error)?;
    reservation.finish().await.map_err(unavailable)?;
    Ok(private_response(
        Json(serde_json::json!({"head_sha": prepared.fork.head()})).into_response(),
    ))
}

struct Prepared {
    fork: ForkSnapshot,
    staged_size: i64,
    secret_mode: SecretProtectionMode,
    codeowners: Vec<String>,
}

impl Prepared {
    fn data<'a>(&'a self, source_branch: &'a str) -> CrossForkSnapshot<'a> {
        CrossForkSnapshot {
            source_branch,
            reference: self.fork.reference(),
            head: self.fork.head(),
            staged_size: self.staged_size,
            secret_mode: self.secret_mode,
            codeowners: &self.codeowners,
        }
    }
}

async fn prepare(
    state: &RepositoryState,
    mutation: &Mutation<'_>,
    target: &ReadRepository,
    source: &ReadRepository,
    branch: &str,
    target_tip: &str,
) -> Result<Prepared, Response> {
    if !valid_branch_name(branch) {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid source branch"));
    }
    let fork = target
        .stage_fork_snapshot(source, branch, target_tip)
        .await
        .map_err(git_error)?;
    let repo_id = mutation.repository.id;
    let secret_mode = state
        .store
        .repo_secret_protection(repo_id)
        .await
        .map_err(unavailable)?;
    if secret_mode != SecretProtectionMode::Disabled {
        let scan = scan_push_secrets(
            state.repositories(),
            target.as_ref(),
            fork.quarantine(),
            &[fork.head().to_owned()],
        )
        .await;
        if !scan.complete() || scan.has_findings() {
            let blocked = secret_mode == SecretProtectionMode::Block;
            let detail = scan.audit_detail(blocked).map_err(unavailable)?;
            state
                .store
                .record_push_secret_scan(repo_id, &mutation.actor.username, &detail)
                .await
                .map_err(unavailable)?;
            if blocked {
                return Err(api_error(
                    StatusCode::FORBIDDEN,
                    "secret protection blocked fork snapshot",
                ));
            }
        }
    }
    let path = target.as_ref().to_owned();
    let staged_size = tokio::task::spawn_blocking(move || repository_bytes(&path))
        .await
        .context("join fork Git storage accounting")
        .map_err(unavailable)?
        .map_err(unavailable)?;
    let view = fork.inspection_view(target).map_err(git_error)?;
    let codeowners =
        automatic_reviewers(view.as_ref().unwrap_or(target), target_tip, fork.head()).await;
    Ok(Prepared {
        fork,
        staged_size,
        secret_mode,
        codeowners,
    })
}

async fn lookup_source_id(
    state: &RepositoryState,
    id: i64,
    actor_id: i64,
) -> Result<ReadableRepository, Response> {
    let repo = state
        .store
        .repository_by_id(id)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "source repo not found"))?;
    let current = state
        .lookup(&repo.namespace, &repo.name, Some(actor_id), false)
        .await?;
    if current.id != id {
        return Err(fork_error(CrossForkError::Changed));
    }
    Ok(current)
}

fn permits_audience(target: &ReadableRepository, source: &ReadableRepository) -> bool {
    !source.is_private || (target.is_private && target.can_write)
}

async fn verify_access(
    state: &RepositoryState,
    target: &ReadableRepository,
    source: &ReadableRepository,
    refresh: bool,
) -> Result<(), Response> {
    if target.is_archived {
        return Err(api_error(StatusCode::FORBIDDEN, "repository is archived"));
    }
    if !permits_audience(target, source) {
        return Err(fork_error(CrossForkError::PrivateDestination));
    }
    if (refresh || source.is_private) && !source.can_write {
        return Err(fork_error(CrossForkError::SourceForbidden));
    }
    if !state
        .store
        .shares_fork_lineage(target.id, source.id)
        .await
        .map_err(unavailable)?
    {
        return Err(fork_error(CrossForkError::Unrelated));
    }
    Ok(())
}

async fn lock_repositories(
    state: &RepositoryState,
    target: i64,
    source: i64,
) -> Result<(forged_git::MergeQueueGuard, forged_git::MergeQueueGuard), Response> {
    if target == source {
        return Err(fork_error(CrossForkError::Unrelated));
    }
    let first = lock_queue(state, target.min(source)).await?;
    let second = lock_queue(state, target.max(source)).await?;
    Ok((first, second))
}

fn short_branch(value: &str) -> &str {
    value.strip_prefix("refs/heads/").unwrap_or(value)
}

fn fork_error(error: CrossForkError) -> Response {
    match error {
        CrossForkError::PullRequest(error) => mutation_error(error),
        CrossForkError::Unrelated => api_error(
            StatusCode::BAD_REQUEST,
            "source and target must share fork lineage",
        ),
        CrossForkError::SourceForbidden => api_error(
            StatusCode::FORBIDDEN,
            "write access to the source fork is required",
        ),
        CrossForkError::PrivateDestination => api_error(
            StatusCode::FORBIDDEN,
            "a private fork requires write access to a private target",
        ),
        CrossForkError::Changed => api_error(
            StatusCode::CONFLICT,
            "fork, pull request, or policy changed; reload and retry",
        ),
        CrossForkError::Quota => {
            api_error(StatusCode::INSUFFICIENT_STORAGE, "storage quota exceeded")
        }
        CrossForkError::Unavailable(error) => unavailable(error),
    }
}

fn git_error(error: anyhow::Error) -> Response {
    eprintln!("fork snapshot unavailable: {error:#}");
    snapshot_unavailable()
}

fn snapshot_unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "could not publish the fork snapshot",
    )
}
