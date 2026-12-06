use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
    routing::get,
};

use super::{api_error, private_response, repository::RepositoryState};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/activity", get(repository))
        .route("/api/activity/global", get(global))
}

async fn repository(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Response> {
    let (repository, actor) = state.authorize(&headers, &owner, &name, false).await?;
    let activity = state
        .store
        .repository_activity(
            &repository,
            actor.map(|user| user.id),
            requested_limit(&uri),
        )
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "repo not found"))?;
    Ok(private_response(Json(activity).into_response()))
}

async fn global(State(state): State<RepositoryState>, uri: Uri) -> Result<Response, Response> {
    let activity = state
        .store
        .global_activity(requested_limit(&uri))
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(activity).into_response()))
}

fn requested_limit(uri: &Uri) -> i64 {
    url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes())
        .find_map(|(key, value)| (key == "limit").then_some(value))
        .and_then(|value| value.parse().ok())
        .unwrap_or_default()
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("repository activity unavailable: {error:#}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "repository activity unavailable",
    )
}
