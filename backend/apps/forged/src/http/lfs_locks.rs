use super::{browse, lfs_upload::require_upload, read_json, repository::RepositoryState};
use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{Identity, LfsLock, ReadableRepository};
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/{owner}/{name}/info/lfs/locks", get(list).post(create))
        .route("/{owner}/{name}/info/lfs/locks/verify", post(verify))
        .route("/{owner}/{name}/info/lfs/locks/{id}/unlock", post(unlock))
}

fn reply(status: StatusCode, body: Value) -> Response {
    (
        status,
        [
            (header::CONTENT_TYPE, "application/vnd.git-lfs+json"),
            (header::CACHE_CONTROL, "private, no-store"),
        ],
        Json(body),
    )
        .into_response()
}

fn error(status: StatusCode, message: &str) -> Response {
    reply(status, json!({"message":message}))
}
fn failed(_: anyhow::Error) -> Response {
    error(StatusCode::SERVICE_UNAVAILABLE, "lock storage unavailable")
}
fn missing() -> Response {
    error(StatusCode::NOT_FOUND, "lock not found")
}
fn render(lock: &LfsLock) -> Value {
    json!({"id":lock.id.to_string(),"path":lock.path,"locked_at":lock.locked_at,"owner":{"name":lock.name}})
}

async fn access(
    state: &RepositoryState,
    headers: &HeaderMap,
    namespace: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity), Response> {
    let name = name.strip_suffix(".git").ok_or_else(missing)?;
    let (repo, actor) = state.authorize(headers, namespace, name, true).await?;
    require_upload(state, &repo, actor.as_ref()).await?;
    Ok((
        repo,
        actor.ok_or_else(|| error(StatusCode::UNAUTHORIZED, "authentication required"))?,
    ))
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Filter {
    cursor: String,
    limit: usize,
    id: Option<i64>,
    path: Option<String>,
}

async fn list(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    headers: HeaderMap,
    Query(filter): Query<Filter>,
) -> Result<Response, Response> {
    let name = name.strip_suffix(".git").ok_or_else(missing)?;
    let (repo, _) = state.authorize_git_read(&headers, &namespace, name).await?;
    page(&state, repo.id, filter, None).await
}

async fn verify(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor) = access(&state, request.headers(), &namespace, &name).await?;
    page(
        &state,
        repo.id,
        read_json(request, 16384).await?,
        Some(actor.id),
    )
    .await
}

async fn page(
    state: &RepositoryState,
    repo: i64,
    filter: Filter,
    owner: Option<i64>,
) -> Result<Response, Response> {
    let after = if filter.cursor.is_empty() {
        0
    } else {
        filter
            .cursor
            .parse::<i64>()
            .ok()
            .filter(|n| *n >= 0)
            .ok_or_else(|| error(StatusCode::BAD_REQUEST, "invalid cursor"))?
    };
    let limit = if filter.limit == 0 {
        100
    } else {
        filter.limit.min(500)
    };
    let mut locks = state
        .store
        .lfs_locks(
            repo,
            after,
            (limit + 1) as i64,
            filter.path.as_deref(),
            filter.id,
        )
        .await
        .map_err(failed)?;
    let more = locks.len() > limit;
    locks.truncate(limit);
    let mut response = if let Some(owner) = owner {
        let (ours, theirs): (Vec<_>, Vec<_>) =
            locks.iter().partition(|lock| lock.owner_id == owner);
        json!({"ours":ours.into_iter().map(render).collect::<Vec<_>>(),"theirs":theirs.into_iter().map(render).collect::<Vec<_>>()})
    } else {
        json!({"locks":locks.iter().map(render).collect::<Vec<_>>()})
    };
    if more && let Some(last) = locks.last() {
        response["next_cursor"] = json!(last.id.to_string());
    }
    Ok(reply(StatusCode::OK, response))
}

#[derive(Deserialize)]
struct Create {
    path: String,
}

async fn create(
    State(state): State<RepositoryState>,
    Path((namespace, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor) = access(&state, request.headers(), &namespace, &name).await?;
    let Create { path } = read_json(request, 16384).await?;
    if !browse::valid_path(&path) || path.contains('\\') || path.len() > 2048 {
        return Err(error(StatusCode::UNPROCESSABLE_ENTITY, "invalid path"));
    }
    let _guard = forged_git::lock_repository_merge_queue(
        state.repositories(),
        repo.id,
        crate::git_access::LOCK_TIMEOUT,
    )
    .await
    .map_err(failed)?;
    if let Some((id, locked_at)) = state
        .store
        .lock_lfs_path(repo.id, actor.id, &path)
        .await
        .map_err(failed)?
    {
        let lock = LfsLock {
            id,
            path,
            locked_at,
            owner_id: actor.id,
            name: actor.username,
        };
        return Ok(reply(StatusCode::CREATED, json!({"lock":render(&lock)})));
    }
    let existing = state
        .store
        .lfs_locks(repo.id, 0, 1, Some(&path), None)
        .await
        .map_err(failed)?;
    Ok(reply(
        StatusCode::CONFLICT,
        json!({"message":"path already locked","lock":existing.first().map(render)}),
    ))
}

#[derive(Deserialize)]
struct Unlock {
    #[serde(default)]
    force: bool,
}

async fn unlock(
    State(state): State<RepositoryState>,
    Path((namespace, name, id)): Path<(String, String, i64)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor) = access(&state, request.headers(), &namespace, &name).await?;
    let Unlock { force } = read_json(request, 16384).await?;
    let _guard = forged_git::lock_repository_merge_queue(
        state.repositories(),
        repo.id,
        crate::git_access::LOCK_TIMEOUT,
    )
    .await
    .map_err(failed)?;
    let lock = state
        .store
        .lfs_locks(repo.id, 0, 1, None, Some(id))
        .await
        .map_err(failed)?
        .pop()
        .ok_or_else(missing)?;
    if actor.id != lock.owner_id && !(force && (repo.can_admin || actor.is_admin)) {
        return Err(error(StatusCode::FORBIDDEN, "lock belongs to another user"));
    }
    if !state
        .store
        .unlock_lfs_path(repo.id, &lock)
        .await
        .map_err(failed)?
    {
        return Err(missing());
    }
    Ok(reply(StatusCode::OK, json!({"lock":render(&lock)})))
}
