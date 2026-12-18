use axum::{
    Json, Router,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{MethodRouter, get},
};
use forged_store::ReadableRepository;
use serde::Serialize;

use super::{
    api_error, browse, private_response, repository::RepositoryState,
    repository_diffs::compare_error,
};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/auth/me", get(me))
        .route("/api/repos/{owner}/{name}", get(repository))
        .route("/api/repos/{owner}/{name}/clone-urls", get(clone_urls))
        .route("/api/repos/{owner}/{name}/empty-state", get(empty_state))
        .route("/api/repos/{owner}/{name}/branches", get(branches))
        .route("/api/repos/{owner}/{name}/commits", get(commits))
        .route(
            "/api/repos/{owner}/{name}/tree/{reference}/",
            get(root_tree),
        )
        .route(
            "/api/repos/{owner}/{name}/tree/{reference}/{*path}",
            browse_path(BrowsePath::Tree),
        )
        .route(
            "/api/repos/{owner}/{name}/blob/{reference}/{*path}",
            browse_path(BrowsePath::Blob),
        )
        .route(
            "/api/repos/{owner}/{name}/history/{reference}/{*path}",
            browse_path(BrowsePath::History),
        )
        .route(
            "/api/repos/{owner}/{name}/blame/{reference}/{*path}",
            browse_path(BrowsePath::Blame),
        )
}

async fn me(State(state): State<RepositoryState>, headers: HeaderMap) -> Response {
    let user = match state.authentication.identify(&headers, false).await {
        Ok(Some(user)) => user,
        Ok(None) => return api_error(StatusCode::UNAUTHORIZED, "not signed in"),
        Err(error) => return error.into_response(),
    };
    (
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(serde_json::json!({
            "id": user.id,
            "username": user.username,
            "email": user.email,
            "is_admin": user.is_admin,
            "email_verified": user.email_verified()
        })),
    )
        .into_response()
}

async fn repository(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    identity: super::write_auth::RequestIdentity,
) -> Result<Response, Response> {
    let repo = state
        .lookup(
            &namespace,
            &name,
            identity.0.map(|(actor, _)| actor.id),
            false,
        )
        .await?;
    Ok(private_response(
        Json(RepositoryDetail {
            can_write: repo.can_write,
            can_admin: repo.can_admin,
            repository: RepositoryDto::summary(repo),
        })
        .into_response(),
    ))
}

async fn clone_urls(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let (repo, viewer) = match state.authorize(&headers, &namespace, &name, false).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some((http, ssh, ssh_host)) = state.clone_addresses(&repo, &uri, &headers) else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "public URL unavailable");
    };
    let mut authed = http.clone();
    if let Some(viewer) = viewer {
        let _ = authed.set_username(&viewer.username);
    }
    private_response(
        Json(serde_json::json!({
            "http_url": http.as_str(),
            "http_url_authed": authed.as_str(),
            "ssh_url": ssh,
            "ssh_host": ssh_host,
        }))
        .into_response(),
    )
}

async fn empty_state(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let (repo, git) = match state.open_browse(&headers, &namespace, &name).await {
        Ok(value) => value,
        Err(response) => return response,
    };
    let Some((http, ssh, _)) = state.clone_addresses(&repo, &uri, &headers) else {
        return api_error(StatusCode::SERVICE_UNAVAILABLE, "public URL unavailable");
    };
    let empty = match git.has_no_branches().await {
        Ok(empty) => empty,
        Err(_) => return api_error(StatusCode::INTERNAL_SERVER_ERROR, "could not read branches"),
    };
    private_response(
        Json(serde_json::json!({
            "empty": empty,
            "owner": repo.namespace,
            "name": repo.name,
            "http_url": http.as_str(),
            "ssh_url": ssh,
            "default_branch": repo.default_branch,
        }))
        .into_response(),
    )
}

async fn branches(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    Query(query): Query<browse::ListingQuery>,
    headers: HeaderMap,
) -> Response {
    match state.open_browse(&headers, &namespace, &name).await {
        Ok((_, git)) => private_response(browse::branches(&git, query).await),
        Err(response) => response,
    }
}

async fn commits(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    match state.open_browse(&headers, &namespace, &name).await {
        Ok((repo, git)) => private_response(browse::commits(&git, &repo, uri.query()).await),
        Err(response) => response,
    }
}

#[derive(Clone, Copy)]
enum BrowsePath {
    Tree,
    Blob,
    History,
    Blame,
}

fn browse_path(operation: BrowsePath) -> MethodRouter<RepositoryState> {
    get(
        move |State(state): State<RepositoryState>,
              Path((namespace, name, reference, path)): Path<(String, String, String, String)>,
              uri: Uri,
              headers: HeaderMap| async move {
            match state.open_browse(&headers, &namespace, &name).await {
                Ok((repo, git)) => private_response(match operation {
                    BrowsePath::Tree => match Query::try_from_uri(&uri) {
                        Ok(Query(query)) => {
                            browse::tree(git, repo.id, &reference, &path, query).await
                        }
                        Err(error) => error.into_response(),
                    },
                    BrowsePath::Blob => browse::blob(&git, &reference, &path).await,
                    BrowsePath::History => file_response(git.file_history(&reference, &path).await),
                    BrowsePath::Blame => file_response(git.blame_path(&reference, &path).await),
                }),
                Err(response) => response,
            }
        },
    )
}

fn file_response<T: Serialize>(result: anyhow::Result<T>) -> Response {
    match result {
        Ok(value) => Json(value).into_response(),
        Err(error) => match error.downcast_ref::<forged_git::CompareError>() {
            Some(forged_git::CompareError::RefNotFound | forged_git::CompareError::InvalidRef) => {
                api_error(StatusCode::NOT_FOUND, "file or ref not found")
            }
            _ => compare_error(error),
        },
    }
}

async fn root_tree(
    State(state): State<RepositoryState>,
    Path((namespace, name, reference)): Path<(String, String, String)>,
    Query(query): Query<browse::ListingQuery>,
    headers: HeaderMap,
) -> Response {
    match state.open_browse(&headers, &namespace, &name).await {
        Ok((repo, git)) => {
            private_response(browse::tree(git, repo.id, &reference, "", query).await)
        }
        Err(response) => response,
    }
}

#[derive(Serialize)]
struct RepositoryDetail {
    #[serde(flatten)]
    repository: RepositoryDto,
    can_write: bool,
    can_admin: bool,
}

#[derive(Serialize)]
pub(super) struct RepositoryDto {
    id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    org_id: Option<i64>,
    owner: String,
    name: String,
    description: String,
    is_private: bool,
    is_archived: bool,
    wiki_enabled: bool,
    parent_id: Option<i64>,
    default_branch: String,
    updated_at: String,
}

impl RepositoryDto {
    pub(super) fn summary(repo: ReadableRepository) -> Self {
        Self {
            id: repo.id,
            org_id: repo.org_id,
            owner: repo.namespace,
            name: repo.name,
            description: repo.description,
            is_private: repo.is_private,
            is_archived: repo.is_archived,
            wiki_enabled: repo.wiki_enabled,
            parent_id: repo.parent_id,
            default_branch: repo.default_branch,
            updated_at: repo.updated_at,
        }
    }
}
