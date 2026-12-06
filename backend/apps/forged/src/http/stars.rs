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
        route = route.post(star).delete(unstar);
    }
    Router::new().route("/api/repos/{owner}/{name}/star", route)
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
    let star = state
        .store
        .repository_star(repo.id, actor.id)
        .await
        .map_err(|error| {
            eprintln!("repository star unavailable: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "repository star unavailable",
            )
        })?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "repo not found"))?;
    Ok(private_response(Json(star).into_response()))
}

async fn star(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    set_star(&state, &headers, &owner, &name, true).await
}

async fn unstar(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    set_star(&state, &headers, &owner, &name, false).await
}

async fn set_star(
    state: &RepositoryState,
    headers: &HeaderMap,
    owner: &str,
    name: &str,
    starred: bool,
) -> Result<Response, Response> {
    let (repo, actor, credential) =
        write_auth::authorize_repository_read_mutation(state, headers, owner, name).await?;
    let star = state
        .store
        .set_repository_star(&repo, &actor, credential, starred)
        .await
        .map_err(|error| {
            write_auth::repository_discussion_error(
                error,
                "repo not found",
                "repository star unavailable",
            )
        })?;
    Ok(private_response(Json(star).into_response()))
}
