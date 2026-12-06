use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{CiCacheUpload, CiCacheUploadError, RepositoryCacheError};
use serde::Deserialize;
use serde_json::json;
use sha2::{Digest, Sha256};

use super::{RepositoryState, authenticated, pipelines::control_error, write_auth};
use crate::http::{api_error, ci_cache_blob as blob, private_response, read_json};

const DOWNLOAD_PREFIX: &str = "/api/ci/cache/download";
const MAX_BYTES: u64 = 5 << 30;
const LOOKUP_LIMIT: usize = 64 << 10;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let router = Router::new()
        .route("/api/repos/{owner}/{name}/ci/cache/lookup", post(lookup))
        .route("/api/ci/cache/download/{id}", get(download));
    if writes {
        router.route("/api/repos/{owner}/{name}/ci/cache/upload", post(upload))
    } else {
        router
    }
}

#[derive(Deserialize)]
struct Lookup {
    key: Option<String>,
    restore_keys: Option<Vec<Option<String>>>,
    os: Option<String>,
    arch: Option<String>,
    extra: Option<String>,
}

async fn lookup(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, method) = authenticated(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let repository = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let query: Lookup = read_json(request, LOOKUP_LIMIT).await?;
    let key = query
        .key
        .as_deref()
        .filter(|key| !key.trim().is_empty() && !key.contains('\0'))
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "key required"))?;
    let version = cache_version(
        query.os.as_deref().unwrap_or_default(),
        query.arch.as_deref().unwrap_or_default(),
        query.extra.as_deref().unwrap_or_default(),
    );
    let keys: Vec<&str> = std::iter::once(key)
        .chain(
            query
                .restore_keys
                .iter()
                .flatten()
                .flatten()
                .map(String::as_str),
        )
        .filter(|key| !key.trim().is_empty() && !key.contains('\0'))
        .collect();
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let hit = state
        .store
        .lookup_repository_cache(&repository, actor.id, credential, &keys, &version)
        .await
        .map_err(cache_error)?;
    let result = if let Some(hit) = hit {
        json!({
            "hit": true,
            "restore_hit": hit.key != key,
            "id": hit.id,
            "size": hit.size,
            "sha256": hit.sha256,
            "download_url": format!("{DOWNLOAD_PREFIX}/{}", hit.id),
        })
    } else {
        json!({"hit": false})
    };
    Ok(private_response(Json(result).into_response()))
}

async fn upload(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (parts, body) = request.into_parts();
    let (actor, method) = authenticated(&state, &parts.headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &parts.headers).await?;
    let repository = state.lookup(&owner, &name, Some(actor.id), false).await?;
    if !repository.can_write {
        return Err(api_error(StatusCode::FORBIDDEN, "write access required"));
    }

    let mut query = std::collections::HashMap::new();
    for (field, value) in
        url::form_urlencoded::parse(parts.uri.query().unwrap_or_default().as_bytes())
    {
        query.entry(field).or_insert(value);
    }
    let value = |name| query.get(name).map_or("", |value| value.as_ref());
    let key = value("key").trim().to_owned();
    if key.is_empty() || key.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "?key= required"));
    }
    let version = cache_version(value("os"), value("arch"), value("extra"));
    blob::check_content_length(&parts.headers, MAX_BYTES)?;

    tokio::time::timeout(blob::UPLOAD_TIMEOUT, async {
        let object_key = blob::new_key(repository.id)?;
        let location = blob::location(state.s3.as_ref(), &object_key);
        let pending = state
            .store
            .register_cache_blob(repository.id, location.clone())
            .await
            .map_err(RepositoryCacheError::from)
            .map_err(cache_error)?;
        let (staged, size, sha256) =
            blob::stage(body, MAX_BYTES, &state.data_dir, &pending).await?;
        let credential = method.account(&parts.headers).ok_or_else(unauthorized)?;
        let reservation = match state
            .store
            .stage_repository_cache(
                &repository,
                &actor,
                credential,
                CiCacheUpload {
                    repo_id: repository.id,
                    key,
                    version,
                    location,
                    size: size as i64,
                    sha256,
                },
                pending,
            )
            .await
        {
            Ok(reservation) => reservation,
            Err(error) => {
                blob::discard_local(&state.data_dir, state.s3.as_ref(), &object_key).await;
                return Err(cache_error(error));
            }
        };
        if !blob::publish_remote(state.s3.as_ref(), &object_key, staged.as_deref(), size).await {
            state.store.cancel_repository_cache(&reservation).await;
            return Err(blob::unavailable());
        }
        let credential = method.account(&parts.headers).ok_or_else(unauthorized)?;
        match state
            .store
            .publish_repository_cache(&repository, &actor, credential, &reservation)
            .await
        {
            Ok(entry) => Ok(blob::created(entry)),
            Err(error) => {
                state.store.cancel_repository_cache(&reservation).await;
                if !matches!(
                    &error,
                    RepositoryCacheError::Unavailable(_)
                        | RepositoryCacheError::Cache(CiCacheUploadError::Unavailable(_))
                ) {
                    blob::discard_local(&state.data_dir, state.s3.as_ref(), &object_key).await;
                }
                Err(cache_error(error))
            }
        }
    })
    .await
    .map_err(|_| api_error(StatusCode::REQUEST_TIMEOUT, "cache upload timed out"))?
}

async fn download(
    State(state): State<RepositoryState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let id = id
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    let (actor, method) = authenticated(&state, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let (repo_id, mut entry) = state
        .store
        .repository_cache_by_id(id, actor.id, credential)
        .await
        .map_err(cache_error)?;
    let object = match blob::open(&state.data_dir, state.s3.as_ref(), repo_id, &entry).await {
        Ok(object) => object,
        Err(error) if error.status() == StatusCode::NOT_FOUND => {
            // A concurrent replacement can remove the old object while
            // keeping the same download ID. Read its current location once.
            let credential = method.account(&headers).ok_or_else(unauthorized)?;
            let (current_repo, current) = state
                .store
                .repository_cache_by_id(id, actor.id, credential)
                .await
                .map_err(cache_error)?;
            if current_repo != repo_id || current.location == entry.location {
                return Err(error);
            }
            entry = current;
            blob::open(&state.data_dir, state.s3.as_ref(), repo_id, &entry).await?
        }
        Err(error) => return Err(error),
    };
    state.store.touch_ci_cache(entry.id).await;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    state
        .store
        .authorize_repository_cache_download(repo_id, actor.id, credential)
        .await
        .map_err(cache_error)?;
    blob::download(object, entry.sha256)
}

fn cache_version(os: &str, arch: &str, extra: &str) -> String {
    let os = if os.is_empty() { "any" } else { os };
    let arch = if arch.is_empty() { "any" } else { arch };
    hex::encode(Sha256::digest(format!("{os}|{arch}|{extra}")))
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "authentication required")
}

fn cache_error(error: RepositoryCacheError) -> Response {
    use RepositoryCacheError::*;
    match error {
        Unauthorized => unauthorized(),
        ReadForbidden => api_error(StatusCode::FORBIDDEN, "read access required"),
        CacheNotFound => api_error(StatusCode::NOT_FOUND, "cache not found"),
        Repository(error) => control_error(error, "repository cache unavailable"),
        Cache(CiCacheUploadError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, "write access required")
        }
        Cache(CiCacheUploadError::Maintenance) => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        Cache(CiCacheUploadError::QuotaExceeded) => {
            api_error(StatusCode::INSUFFICIENT_STORAGE, "storage quota exceeded")
        }
        Cache(CiCacheUploadError::InvalidLease) => {
            api_error(StatusCode::CONFLICT, "cache upload reservation expired")
        }
        Cache(CiCacheUploadError::Conflict) => api_error(
            StatusCode::CONFLICT,
            "cache key and version are already in use",
        ),
        Cache(CiCacheUploadError::Unavailable(error)) | Unavailable(error) => {
            eprintln!("repository CI cache unavailable: {error:#}");
            blob::unavailable()
        }
    }
}
