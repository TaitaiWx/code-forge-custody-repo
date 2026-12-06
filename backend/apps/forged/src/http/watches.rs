use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};

use super::{api_error, private_response, repository::RepositoryState, write_auth};

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut route = get(status);
    if writes {
        route = route.post(watch).delete(unwatch);
    }
    Router::new().route("/api/repos/{owner}/{name}/watch", route)
}

async fn status(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = write_auth::identify(&state.store, &headers)
        .await?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let watching = state
        .store
        .repository_watch_status(repo.id, actor.id)
        .await
        .map_err(|error| {
            eprintln!("repository watch unavailable: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "repository watch unavailable",
            )
        })?;
    Ok(response(watching))
}

async fn watch(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    set_watch(&state, &headers, &owner, &name, true).await
}

async fn unwatch(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    set_watch(&state, &headers, &owner, &name, false).await
}

async fn set_watch(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    watching: bool,
) -> Result<Response, Response> {
    let (repo, actor, credential) =
        write_auth::authorize_repository_read_mutation(state, headers, owner, name).await?;
    state
        .store
        .set_repository_watch(&repo, &actor, credential, watching)
        .await
        .map_err(|error| {
            write_auth::repository_discussion_error(
                error,
                "repo not found",
                "repository watch unavailable",
            )
        })?;
    Ok(response(watching))
}

fn response(watching: bool) -> Response {
    private_response(Json(serde_json::json!({"watching": watching})).into_response())
}
