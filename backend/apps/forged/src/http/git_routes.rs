use axum::{
    Router,
    extract::{Path, State},
    http::{HeaderMap, Method, StatusCode, Uri},
    response::Response,
    routing::{MethodRouter, get, post},
};

use super::{
    archives, git_error, lfs, lfs_upload as uploads, receive, repository::RepositoryState,
    transport,
};
use archives::ArchiveRequest;
use forged_concurrency::CiTiming;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .merge(super::lfs_locks::router())
        .route(
            "/{owner}/{name}/info/lfs/objects/{oid}/tus/{size}",
            axum::routing::head(uploads::resume).patch(uploads::resume),
        )
        .route("/{owner}/{name}/info/refs", get(info_refs))
        .route("/{owner}/{name}/git-upload-pack", post(upload_pack))
        .route("/{owner}/{name}/git-receive-pack", post(receive_pack))
        .route("/{owner}/{name}/info/lfs/objects/batch", post(lfs_batch))
        .route(
            "/{owner}/{name}/info/lfs/objects/{oid}",
            get(lfs_download).put(lfs_upload),
        )
        .route("/{owner}/{name}/archive/{*spec}", archive_route("archive"))
        .route("/{owner}/{name}/tar.gz/{*spec}", archive_route("tar.gz"))
        .route("/{owner}/{name}/tarball/{*spec}", archive_route("tarball"))
        .route("/{owner}/{name}/zipball/{*spec}", archive_route("zipball"))
}

async fn info_refs(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    uri: Uri,
    headers: HeaderMap,
) -> Response {
    let Some(name) = name.strip_suffix(".git") else {
        return git_error(StatusCode::NOT_FOUND, "repo not found");
    };
    let service = uri.query().and_then(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .find_map(|(key, value)| (key == "service").then_some(value))
    });
    match service.as_deref() {
        Some("git-upload-pack") => (),
        Some("git-receive-pack") => {
            return receive::advertise(&state, &headers, &namespace, name).await;
        }
        _ => return git_error(StatusCode::BAD_REQUEST, "unsupported service"),
    }
    let start = CiTiming::capture();
    let (_, repo, actor) = match state.open_git(&headers, &namespace, name).await {
        Ok(repository) => repository,
        Err(response) => return response,
    };
    let response = transport::advertisement(&repo, transport::Service::Upload).await;
    if let Some(id) = actor {
        start.record("clone_discovery", id);
        CiTiming::capture().record("clone_advertised", id);
    }
    response
}

async fn upload_pack(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    request: axum::extract::Request,
) -> Response {
    let Some(name) = name.strip_suffix(".git") else {
        return git_error(StatusCode::NOT_FOUND, "repo not found");
    };
    let start = CiTiming::capture();
    let (_, repo, actor) = match state.open_git(request.headers(), &namespace, name).await {
        Ok(repository) => repository,
        Err(response) => return response,
    };
    if let Some(id) = actor {
        start.record("clone_request", id);
        CiTiming::capture().record("clone_authorized", id);
    }
    let response = transport::upload_pack(&state, &repo, request, actor).await;
    if let Some(id) = actor {
        CiTiming::capture().record("clone_response", id);
    }
    response
}

async fn receive_pack(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    request: axum::extract::Request,
) -> Response {
    let Some(name) = name.strip_suffix(".git") else {
        return git_error(StatusCode::NOT_FOUND, "repo not found");
    };
    receive::rpc(&state, &namespace, name, request).await
}

async fn lfs_batch(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    request: axum::extract::Request,
) -> Response {
    let Some(name) = name.strip_suffix(".git") else {
        return git_error(StatusCode::NOT_FOUND, "repo not found");
    };
    match state
        .authorize_git_read(request.headers(), &namespace, name)
        .await
    {
        Ok((repo, actor)) => lfs::batch(&state, &repo, actor.as_ref(), request).await,
        Err(response) => response,
    }
}

async fn lfs_download(
    State(state): State<RepositoryState>,
    Path((namespace, name, mut oid)): Path<(String, String, String)>,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let Some(name) = name.strip_suffix(".git") else {
        return git_error(StatusCode::NOT_FOUND, "repo not found");
    };
    oid.make_ascii_lowercase();
    match state.authorize_git_read(&headers, &namespace, name).await {
        Ok((repo, _)) => lfs::download(&state, &repo, &oid, &method, &headers).await,
        Err(response) => response,
    }
}

async fn lfs_upload(
    State(state): State<RepositoryState>,
    Path((namespace, name, mut oid)): Path<(String, String, String)>,
    request: axum::extract::Request,
) -> Response {
    let Some(name) = name.strip_suffix(".git") else {
        return git_error(StatusCode::NOT_FOUND, "repo not found");
    };
    let (repo, actor) = match state
        .authorize(request.headers(), &namespace, name, true)
        .await
    {
        Ok(value) => value,
        Err(response) => return response,
    };
    oid.make_ascii_lowercase();
    uploads::upload(state, repo, actor.as_ref(), &oid, request).await
}

fn archive_route(kind: &'static str) -> MethodRouter<RepositoryState> {
    get(
        move |State(state),
              Path((namespace, name, spec)): Path<(String, String, String)>,
              method,
              headers| { archive(state, namespace, name, kind, spec, method, headers) },
    )
}

async fn archive(
    state: RepositoryState,
    namespace: String,
    name: String,
    kind: &str,
    spec: String,
    method: Method,
    headers: HeaderMap,
) -> Response {
    let request = match ArchiveRequest::parse(kind, &spec) {
        Some(Ok(request)) => request,
        Some(Err(response)) => return response,
        None => return git_error(StatusCode::NOT_FOUND, "not found"),
    };
    let (repo, git, _) = match state.open_git(&headers, &namespace, &name).await {
        Ok(repository) => repository,
        Err(response) => return response,
    };
    archives::serve(&git, &repo.name, &method, request).await
}
