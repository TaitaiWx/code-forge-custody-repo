mod deployments;
mod pipelines;
mod repository_cache;
mod secrets;

use std::time::Duration;

use axum::{
    Router,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use forged_store::{Identity, ReadableRepository, RunnerScope};

use super::{api_error, repository::RepositoryState, write_auth};

pub(super) fn router() -> Router<RepositoryState> {
    pipelines::router()
        .merge(deployments::router())
        .merge(secrets::router())
}

pub(super) fn cache_router(writes: bool) -> Router<RepositoryState> {
    repository_cache::router(writes)
}

async fn authorize_read(
    state: &RepositoryState,
    headers: &HeaderMap,
    namespace: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity), Response> {
    let (actor, _) = authenticated(state, headers).await?;
    let repository = state.lookup(namespace, name, Some(actor.id), false).await?;
    Ok((repository, actor))
}

async fn authorize_write(
    state: &RepositoryState,
    headers: &HeaderMap,
    namespace: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity), Response> {
    let (actor, credential) = authenticated(state, headers).await?;
    write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
    let repository = state.lookup(namespace, name, Some(actor.id), false).await?;
    if !repository.can_write {
        return Err(api_error(StatusCode::FORBIDDEN, "write access required"));
    }
    Ok((repository, actor))
}

async fn authorize_admin(
    state: &RepositoryState,
    headers: &HeaderMap,
    namespace: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity), Response> {
    let (repository, actor) = authorize_write(state, headers, namespace, name).await?;
    require_admin(state, repository.id, actor.id).await?;
    Ok((repository, actor))
}

async fn authenticated(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<(Identity, write_auth::Credential), Response> {
    write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))
}

async fn require_admin(
    state: &RepositoryState,
    repo_id: i64,
    actor_id: i64,
) -> Result<(), Response> {
    let access = state
        .store
        .runner_scope_access(
            actor_id,
            &RunnerScope {
                repo_id: Some(repo_id),
                org_id: None,
            },
        )
        .await
        .map_err(store_unavailable)?;
    if !access.scope_exists || !access.is_active {
        return Err(api_error(StatusCode::NOT_FOUND, "repo not found"));
    }
    if !access.can_admin {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "repository administration required",
        ));
    }
    Ok(())
}

async fn lock_write_policy(
    state: &RepositoryState,
    repo_id: i64,
) -> Result<forged_git::MergeQueueGuard, Response> {
    forged_git::lock_repository_merge_queue(state.repositories(), repo_id, Duration::from_secs(5))
        .await
        .map_err(|_| api_error(StatusCode::SERVICE_UNAVAILABLE, "repository policy is busy"))
}

fn store_unavailable(error: anyhow::Error) -> Response {
    eprintln!("CI controls database unavailable: {error:#}");
    api_error(StatusCode::SERVICE_UNAVAILABLE, "database unavailable")
}
