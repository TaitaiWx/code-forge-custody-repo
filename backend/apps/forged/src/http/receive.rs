use axum::{
    extract::Request,
    http::{HeaderMap, StatusCode},
    response::Response,
};
use forged_concurrency::CiTiming;
use forged_store::{Identity, ReadableRepository};

use super::{
    git_error,
    repository::{RepositoryState, access_error},
    transport, writes_unavailable,
};
use crate::git_receive::ReceiveError;

pub(super) async fn advertise(
    state: &RepositoryState,
    headers: &HeaderMap,
    namespace: &str,
    name: &str,
) -> Response {
    if state.receive.is_none() {
        return writes_unavailable();
    }
    let start = CiTiming::capture();
    let (repo, actor) = match authorize(state, headers, namespace, name).await {
        Ok(authorized) => authorized,
        Err(response) => return response,
    };
    start.record("push_discovery", actor.id);
    let git = match state.open_authorized(repo, Some(actor.id), true).await {
        Ok((current, git)) if current.can_write => git,
        Ok(_) => return git_error(StatusCode::FORBIDDEN, "repository is read-only"),
        Err(response) => return response,
    };
    let response = transport::advertisement(&git, transport::Service::Receive).await;
    CiTiming::capture().record("push_advertised", actor.id);
    response
}

pub(super) async fn rpc(
    state: &RepositoryState,
    namespace: &str,
    name: &str,
    request: Request,
) -> Response {
    let Some(settings) = state.receive.as_ref() else {
        return writes_unavailable();
    };
    let start = CiTiming::capture();
    let (repo, actor) = match authorize(state, request.headers(), namespace, name).await {
        Ok(authorized) => authorized,
        Err(response) => return response,
    };
    start.record("push_request", actor.id);
    CiTiming::capture().record("push_authorized", actor.id);
    let prepared = match settings.prepare(&state.store, repo, &actor).await {
        Ok(prepared) => prepared,
        Err(ReceiveError::Repository(error)) => return access_error(error, true),
        Err(ReceiveError::ReadOnly) => {
            return git_error(
                StatusCode::FORBIDDEN,
                "repository is read-only for this account",
            );
        }
        Err(ReceiveError::Maintenance) => {
            return git_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "Forge is in maintenance mode",
            );
        }
        Err(ReceiveError::PolicyUnavailable(error)) if error.is::<forged_git::PackQueueFull>() => {
            return transport::pack_busy();
        }
        Err(ReceiveError::PolicyUnavailable(error)) => {
            eprintln!("Git receive policy unavailable: {error:#}");
            return git_error(StatusCode::SERVICE_UNAVAILABLE, "push policy unavailable");
        }
    };
    CiTiming::capture().record("push_prepared", actor.id);
    let response = transport::rpc(
        transport::Service::Receive,
        request,
        settings.spawn(prepared, &actor, None),
    )
    .await;
    CiTiming::capture().record("push_response", actor.id);
    response
}

async fn authorize(
    state: &RepositoryState,
    headers: &HeaderMap,
    namespace: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity), Response> {
    let (repo, actor) = state.authorize(headers, namespace, name, true).await?;
    let actor = actor.ok_or_else(|| git_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    if repo.is_archived {
        return Err(git_error(
            StatusCode::FORBIDDEN,
            "repo is archived (read-only)",
        ));
    }
    if !repo.can_write {
        return Err(git_error(StatusCode::FORBIDDEN, "forbidden"));
    }
    Ok((repo, actor))
}
