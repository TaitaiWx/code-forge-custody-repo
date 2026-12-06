use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use serde::Deserialize;
use serde_json::json;

use super::{
    super::{api_error, private_response, write_auth},
    Error, RepositoryState, package, valid_segment,
};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/packages", get(list_mine))
        .route("/api/packages/{owner}", get(list_owner))
        .route("/api/packages/{owner}/{registry}/{*name}", get(get_package))
}

async fn list_mine(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = write_auth::identify(&state.store, &headers)
        .await?
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "owner required"))?;
    let packages = state
        .store
        .readable_packages(&actor.username, None, Some(&actor))
        .await
        .map_err(|error| api_registry_error(error.into()))?;
    Ok(private_response(Json(packages).into_response()))
}

async fn list_owner(
    State(state): State<RepositoryState>,
    Path(owner): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = write_auth::identify(&state.store, &headers)
        .await?
        .map(|(actor, _)| actor);
    let packages = state
        .store
        .readable_packages(&owner, None, actor.as_ref())
        .await
        .map_err(|error| api_registry_error(error.into()))?;
    Ok(private_response(Json(packages).into_response()))
}

#[derive(Deserialize)]
struct PackageQuery {
    #[serde(default)]
    scope: String,
}

async fn get_package(
    State(state): State<RepositoryState>,
    Path((owner, registry, name)): Path<(String, String, String)>,
    Query(query): Query<PackageQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    if !name.split('/').all(valid_segment) || !valid_segment(&owner) || !valid_segment(&registry) {
        return Err(api_registry_error(Error::Invalid));
    }
    let actor = write_auth::identify(&state.store, &headers)
        .await?
        .map(|(actor, _)| actor);
    let package = package(
        &state,
        &owner,
        &registry,
        &query.scope,
        &name,
        actor.as_ref(),
    )
    .await
    .map_err(api_registry_error)?;
    let versions = state
        .store
        .package_versions(package.id)
        .await
        .map_err(|error| api_registry_error(error.into()))?;
    Ok(private_response(
        Json(json!({"package": package, "versions": versions})).into_response(),
    ))
}

pub(super) fn api_registry_error(error: Error) -> Response {
    api_error(error.status(), error.message())
}
