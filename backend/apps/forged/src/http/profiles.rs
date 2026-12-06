use axum::{
    Json, Router,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};

use super::{api::RepositoryDto, api_error, private_response, repository::RepositoryState};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new().route("/api/users/{username}", get(profile))
}

async fn profile(
    State(state): State<RepositoryState>,
    Path(username): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let viewer = state
        .authentication
        .identify(&headers, false)
        .await
        .map_err(IntoResponse::into_response)?;
    let profile = state
        .store
        .public_profile(&username, viewer.map(|user| user.id))
        .await
        .map_err(|error| {
            eprintln!("user profile unavailable: {error:#}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, "user profile unavailable")
        })?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "user not found"))?;
    let repositories = |items: Vec<_>| {
        items
            .into_iter()
            .map(RepositoryDto::summary)
            .collect::<Vec<_>>()
    };
    Ok(private_response(
        Json(serde_json::json!({
            "user": profile.user,
            "repos": repositories(profile.repos),
            "starred": repositories(profile.starred),
            "activity": profile.activity,
        }))
        .into_response(),
    ))
}
