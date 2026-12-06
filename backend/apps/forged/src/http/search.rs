use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::MAX_SEARCH_QUERY_BYTES;
use serde::Deserialize;

use super::{api_error, private_response, repository::RepositoryState};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/search", get(code))
        .route("/api/search/entities", get(entities))
        .route("/api/users/search", get(users))
}

#[derive(Deserialize)]
struct SearchQuery {
    q: Option<String>,
}

impl SearchQuery {
    fn value(&self) -> Result<&str, Response> {
        let query = self.q.as_deref().unwrap_or_default().trim();
        if query.len() > MAX_SEARCH_QUERY_BYTES || query.contains('\0') {
            return Err(api_error(StatusCode::BAD_REQUEST, "invalid search query"));
        }
        Ok(query)
    }
}

async fn code(
    State(state): State<RepositoryState>,
    Query(input): Query<SearchQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let query = input.value()?;
    let viewer = state
        .authentication
        .identify(&headers, false)
        .await
        .map_err(IntoResponse::into_response)?;
    let hits = state
        .store
        .search_indexed_code(viewer.map(|user| user.id), query, 50)
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(hits).into_response()))
}

async fn entities(
    State(state): State<RepositoryState>,
    Query(input): Query<SearchQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let query = input.value()?;
    let viewer = state
        .authentication
        .identify(&headers, false)
        .await
        .map_err(IntoResponse::into_response)?;
    let hits = state
        .store
        .search_entities(viewer.map(|user| user.id), query)
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(hits).into_response()))
}

async fn users(
    State(state): State<RepositoryState>,
    Query(input): Query<SearchQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let viewer = state
        .authentication
        .identify(&headers, false)
        .await
        .map_err(IntoResponse::into_response)?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "sign in to search users"))?;
    let hits = state
        .store
        .search_users(viewer.id, input.value()?)
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(hits).into_response()))
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("search unavailable: {error:#}");
    api_error(StatusCode::SERVICE_UNAVAILABLE, "search unavailable")
}
