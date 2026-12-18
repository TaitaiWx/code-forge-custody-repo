use axum::{
    Json, Router,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use forged_store::{Identity, PipelineControlError, ReadableRepository, RunnerScope};

use super::{api_error, private_response, repository::RepositoryState, write_auth};

pub(super) fn router() -> Router<RepositoryState> {
    create::router()
        .merge(collaborators::router())
        .merge(files::router())
        .merge(fork::router())
        .merge(imports::router())
        .merge(initialize::router())
        .merge(protections::router())
        .merge(push_mirrors::router())
        .merge(settings::router())
        .merge(transfer::router())
        .merge(webhooks::router())
        .merge(wiki::router())
}

pub(crate) use imports::recover_batch_leases as recover_repository_imports;
pub(super) use secret_history::router as secret_history_router;
pub(super) use tags::router as tag_router;

async fn identify(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<(Identity, write_auth::Credential), Response> {
    write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))
}

async fn authorize_read(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity), Response> {
    let (actor, _) = identify(state, headers).await?;
    let repo = state.lookup(owner, name, Some(actor.id), false).await?;
    Ok((repo, actor))
}

pub(super) async fn authorize_admin_read(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity), Response> {
    let (repo, actor) = authorize_read(state, headers, owner, name).await?;
    require_admin(state, repo.id, actor.id).await?;
    Ok((repo, actor))
}

pub(super) async fn authorize_admin_write(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity), Response> {
    let (actor, credential) = identify(state, headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
    let repo = state.lookup(owner, name, Some(actor.id), false).await?;
    require_admin(state, repo.id, actor.id).await?;
    Ok((repo, actor))
}

async fn require_admin(
    state: &RepositoryState,
    repo_id: i64,
    actor_id: i64,
) -> Result<(), Response> {
    let scope = RunnerScope {
        repo_id: Some(repo_id),
        org_id: None,
    };
    let access = state
        .store
        .runner_scope_access(actor_id, &scope)
        .await
        .map_err(unavailable)?;
    if !access.scope_exists || !access.is_active {
        return Err(api_error(StatusCode::NOT_FOUND, "repo not found"));
    }
    if !access.can_admin {
        return Err(api_error(StatusCode::FORBIDDEN, "owner or admin only"));
    }
    Ok(())
}

pub(super) async fn lock_write_policy(
    state: &RepositoryState,
    id: i64,
) -> Result<forged_git::MergeQueueGuard, Response> {
    forged_git::lock_repository_merge_queue(
        state.repositories(),
        id,
        crate::git_access::LOCK_TIMEOUT,
    )
    .await
    .map_err(|_| api_error(StatusCode::CONFLICT, "repository policy is busy"))
}

pub(super) fn mutation_error(error: PipelineControlError) -> Response {
    match error {
        PipelineControlError::RepositoryNotFound => {
            api_error(StatusCode::NOT_FOUND, "repo not found")
        }
        PipelineControlError::RepositoryChanged => {
            api_error(StatusCode::CONFLICT, "repository changed; reload and retry")
        }
        PipelineControlError::Forbidden => api_error(StatusCode::FORBIDDEN, "owner or admin only"),
        PipelineControlError::Maintenance(message) => private_response(
            (
                StatusCode::SERVICE_UNAVAILABLE,
                Json(serde_json::json!({ "error": message })),
            )
                .into_response(),
        ),
        PipelineControlError::Unavailable(error) => unavailable(error),
        error => {
            eprintln!("repository mutation failed: {error:?}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "repository unavailable")
        }
    }
}

pub(super) fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("repository mutation unavailable: {error:#}");
    api_error(StatusCode::SERVICE_UNAVAILABLE, "repository unavailable")
}
mod collaborators;
mod create;
mod files;
mod fork;
mod imports;
mod initialize;
mod protections;
mod push_mirrors;
mod secret_history;
mod settings;
mod tags;
mod transfer;
mod webhooks;
mod wiki;
