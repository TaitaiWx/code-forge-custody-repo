use std::sync::Arc;

use axum::{
    Extension, Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, patch, post},
};
use forged_git::RepositoryReadLock;
use forged_store::{
    AccountCredential, Identity, PipelineControlError, PushMirror, PushMirrorConfig,
    PushMirrorError, ReadableRepository,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use zeroize::Zeroizing;

use crate::{
    ci_secret_crypto,
    git_access::LOCK_TIMEOUT,
    http::{api_error, private_response, read_json, write_auth},
    push_mirrors::{DestinationError, Policy},
};

use super::{RepositoryState, identify, mutation_error, protections::AuditMetadata, require_admin};

const MIRRORS: &str = "/api/repos/{owner}/{name}/push-mirrors";
const MIRROR: &str = "/api/repos/{owner}/{name}/push-mirrors/{mirror_id}";
const BODY_LIMIT: usize = 8 << 10;
const INVALID_BODY: &str = "invalid push mirror configuration";
const INACTIVE: &str = "synchronization requires an enabled mirror and an active repository";

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route(MIRRORS, get(list).post(create))
        .route(MIRROR, patch(update).delete(delete))
        .route(
            "/api/repos/{owner}/{name}/push-mirrors/{mirror_id}/sync",
            post(sync),
        )
}

async fn list(
    State(state): State<RepositoryState>,
    Extension(policy): Extension<Arc<Policy>>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, auth) = identify(&state, &headers).await?;
    let repo = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let credential = auth.account(&headers).ok_or_else(unauthorized)?;
    let mirrors = state
        .store
        .list_push_mirrors(&repo, &actor, credential)
        .await
        .map_err(|error| mirror_error(error, "could not read push mirrors"))?;
    Ok(private_response(
        Json(json!({"available": policy.available(), "mirrors": mirrors})).into_response(),
    ))
}

async fn create(
    State(state): State<RepositoryState>,
    Extension(policy): Extension<Arc<Policy>>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    let audit = AuditMetadata::from_request(&request);
    let mut fields = read_json::<Option<Map<String, Value>>>(request, BODY_LIMIT)
        .await
        .map_err(|_| invalid_body())?
        .unwrap_or_default();
    let url = fields.remove("url").unwrap_or(Value::Null);
    let url = serde_json::from_value::<Option<String>>(url)
        .map_err(|_| invalid_body())?
        .unwrap_or_default();
    let changes = serde_json::from_value(Value::Object(fields)).map_err(|_| invalid_body())?;
    let url = policy.destination(url.trim()).map_err(destination_error)?;
    let mut config = PushMirrorConfig {
        url: url.to_string(),
        username: String::new(),
        credential: String::new(),
        enabled: true,
        prune_deleted: false,
        overwrite_diverged: false,
    };
    apply_changes(&state, &mut config, changes).await?;
    let _location = hold_location(&state, repo.id).await?;
    let mirror = state
        .store
        .create_push_mirror(&repo, &audit.for_actor(&actor), credential, &config)
        .await
        .map_err(update_error)?;
    Ok(private_response(
        (StatusCode::CREATED, Json(mirror)).into_response(),
    ))
}

async fn update(
    State(state): State<RepositoryState>,
    Extension(policy): Extension<Arc<Policy>>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) = authorize_write(&state, &headers, &owner, &name).await?;
    let id = parse_id(&id)?;
    let audit = AuditMetadata::from_request(&request);
    let changes = read_json::<Option<Changes>>(request, BODY_LIMIT)
        .await
        .map_err(|_| invalid_body())?
        .unwrap_or_default();
    let _location = hold_location(&state, repo.id).await?;
    let _lock = hold_mirror(&state, repo.id, id).await?;
    let mut config = load_mirror(&state, repo.id, id).await?.config;
    apply_changes(&state, &mut config, changes).await?;
    if config.enabled {
        policy.destination(&config.url).map_err(destination_error)?;
    }
    let mirror = state
        .store
        .update_push_mirror(&repo, &audit.for_actor(&actor), credential, id, &config)
        .await
        .map_err(update_error)?;
    Ok(private_response(Json(mirror).into_response()))
}

async fn delete(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor, credential) =
        authorize_write(&state, request.headers(), &owner, &name).await?;
    let id = parse_id(&id)?;
    let _location = hold_location(&state, repo.id).await?;
    let _lock = hold_mirror(&state, repo.id, id).await?;
    let audit = AuditMetadata::from_request(&request);
    state
        .store
        .delete_push_mirror(&repo, &audit.for_actor(&actor), credential, id)
        .await
        .map_err(update_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn sync(
    State(state): State<RepositoryState>,
    Extension(policy): Extension<Arc<Policy>>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor, credential) =
        authorize_write(&state, request.headers(), &owner, &name).await?;
    let id = parse_id(&id)?;
    let _location = hold_location(&state, repo.id).await?;
    let refreshed = state
        .lookup(&repo.namespace, &repo.name, Some(actor.id), false)
        .await?;
    if refreshed.id != repo.id {
        return Err(mutation_error(PipelineControlError::RepositoryChanged));
    }
    let repo = refreshed;
    load_mirror(&state, repo.id, id).await?;
    let _lock = forged_git::try_lock_push_mirror(state.repositories(), id)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "could not lock the push mirror",
            )
        })?
        .ok_or_else(|| api_error(StatusCode::CONFLICT, "push mirror is already synchronizing"))?;
    let current = load_mirror(&state, repo.id, id).await?;
    if !current.config.enabled || repo.is_archived {
        return Err(api_error(StatusCode::CONFLICT, INACTIVE));
    }
    policy
        .destination(&current.config.url)
        .map_err(destination_error)?;
    let audit = AuditMetadata::from_request(&request);
    let mirror = state
        .store
        .request_push_mirror_sync(&repo, &audit.for_actor(&actor), credential, id)
        .await
        .map_err(update_error)?;
    Ok(private_response(
        (StatusCode::ACCEPTED, Json(mirror)).into_response(),
    ))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct Changes {
    username: Option<String>,
    token: Option<String>,
    enabled: Option<bool>,
    prune_deleted: Option<bool>,
    overwrite_diverged: Option<bool>,
}

async fn apply_changes(
    state: &RepositoryState,
    config: &mut PushMirrorConfig,
    changes: Changes,
) -> Result<(), Response> {
    if let Some(username) = changes.username {
        config.username = username.trim().to_owned();
    }
    if config.username.len() > 256
        || config.username.contains(':')
        || config.username.chars().any(char::is_control)
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid mirror username",
        ));
    }
    if let Some(token) = changes.token {
        let token = Zeroizing::new(token);
        if token.len() > 4096 || token.chars().any(char::is_control) {
            return Err(api_error(StatusCode::BAD_REQUEST, "invalid mirror token"));
        }
        config.credential = if token.is_empty() {
            String::new()
        } else {
            let failure = || {
                api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "could not encrypt the mirror credential",
                )
            };
            let key = ci_secret_crypto::load_key(&state.data_dir)
                .await
                .map_err(|_| failure())?;
            ci_secret_crypto::encrypt(&key, &token).map_err(|_| failure())?
        };
    }
    if !config.credential.is_empty() && config.username.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "a username is required for a mirror token",
        ));
    }
    config.enabled = changes.enabled.unwrap_or(config.enabled);
    config.prune_deleted = changes.prune_deleted.unwrap_or(config.prune_deleted);
    config.overwrite_diverged = changes
        .overwrite_diverged
        .unwrap_or(config.overwrite_diverged);
    Ok(())
}

async fn authorize_write<'a>(
    state: &RepositoryState,
    headers: &'a HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity, AccountCredential<'a>), Response> {
    let (repo, actor, credential) =
        write_auth::authorize_repository_read_mutation(state, headers, owner, name).await?;
    require_admin(state, repo.id, actor.id)
        .await
        .map_err(|error| {
            if error.status() == StatusCode::FORBIDDEN {
                api_error(StatusCode::FORBIDDEN, "repository administrator required")
            } else {
                error
            }
        })?;
    Ok((repo, actor, credential))
}

async fn hold_location(state: &RepositoryState, repo: i64) -> Result<RepositoryReadLock, Response> {
    forged_git::lock_repository_for_read(state.repositories(), repo, LOCK_TIMEOUT)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::CONFLICT,
                "repository location is busy; retry shortly",
            )
        })
}

async fn hold_mirror(
    state: &RepositoryState,
    repo: i64,
    id: i64,
) -> Result<std::fs::File, Response> {
    load_mirror(state, repo, id).await?;
    forged_git::lock_push_mirror(state.repositories(), id, LOCK_TIMEOUT)
        .await
        .map_err(|_| {
            let mut response = api_error(
                StatusCode::CONFLICT,
                "push mirror is synchronizing; retry shortly",
            );
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, header::HeaderValue::from_static("1"));
            response
        })
}

async fn load_mirror(state: &RepositoryState, repo: i64, id: i64) -> Result<PushMirror, Response> {
    state
        .store
        .get_push_mirror(repo, id)
        .await
        .map_err(|error| update_error(PushMirrorError::Repository(error.into())))?
        .ok_or_else(not_found)
}

fn parse_id(value: &str) -> Result<i64, Response> {
    value
        .parse()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(not_found)
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "unauthorized")
}

fn invalid_body() -> Response {
    api_error(StatusCode::BAD_REQUEST, INVALID_BODY)
}

fn not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "push mirror not found")
}

fn destination_error(error: DestinationError) -> Response {
    match error {
        DestinationError::InvalidUrl => api_error(
            StatusCode::BAD_REQUEST,
            "use an HTTP or HTTPS repository URL without embedded credentials, a query, or a fragment",
        ),
        DestinationError::NotAllowed => api_error(
            StatusCode::FORBIDDEN,
            "the destination origin is not allowed by the Forge operator",
        ),
    }
}

fn update_error(error: PushMirrorError) -> Response {
    mirror_error(error, "could not update push mirror")
}

fn mirror_error(error: PushMirrorError, failure: &'static str) -> Response {
    match error {
        PushMirrorError::NotFound => not_found(),
        PushMirrorError::Unauthorized => unauthorized(),
        PushMirrorError::Inactive => api_error(StatusCode::CONFLICT, INACTIVE),
        PushMirrorError::Limit => api_error(
            StatusCode::CONFLICT,
            "a repository can have at most 10 push mirrors",
        ),
        PushMirrorError::Exists => api_error(
            StatusCode::CONFLICT,
            "this repository already has a mirror for that destination",
        ),
        PushMirrorError::Repository(PipelineControlError::Forbidden) => {
            api_error(StatusCode::FORBIDDEN, "repository administrator required")
        }
        PushMirrorError::Repository(PipelineControlError::Unavailable(error)) => {
            eprintln!("push mirror settings unavailable: {error:#}");
            api_error(StatusCode::SERVICE_UNAVAILABLE, failure)
        }
        PushMirrorError::Repository(error) => mutation_error(error),
    }
}
