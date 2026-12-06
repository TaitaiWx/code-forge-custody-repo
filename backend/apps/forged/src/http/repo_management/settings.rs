use std::{
    fs::File,
    net::SocketAddr,
    path::{Path as FsPath, PathBuf},
};

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{patch, post},
};
use forged_store::{
    CiRequestContext, Identity, LoginContext, PipelineControlError, ReadableRepository,
    StorageAdminError, Store,
};
use serde::Deserialize;

use crate::{
    git_access::LOCK_TIMEOUT,
    repository_deletion::{DeletionOutcome, delete_pending, verify_repository_files},
};

use super::super::{api_error, private_response, read_json, write_auth};
use super::{RepositoryState, authorize_admin_write, identify, lock_write_policy, mutation_error};

const SETTINGS_BODY_LIMIT: usize = 64 * 1024;
const REPO_LOCATION_BUSY: &str = "repository location is busy; retry shortly";

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}", patch(update).delete(delete))
        .route("/api/repos/{owner}/{name}/archive", post(archive))
        .route(
            "/api/admin/trash/repo/{id}/restore",
            post(restore_repository),
        )
        .route("/api/admin/trash/user/{id}/restore", post(restore_account))
}

#[derive(Default, Deserialize)]
struct SettingsRequest {
    description: Option<String>,
    is_private: Option<bool>,
    default_branch: Option<String>,
}

async fn update(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor) = authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let body = read_json::<Option<SettingsRequest>>(request, SETTINGS_BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let _queue = lock_write_policy(&state, repo.id).await?;
    let _location = lock_location(&state, repo.id).await?;
    let requested_branch = body.default_branch.as_deref().unwrap_or_default();
    let approval_root = if !requested_branch.is_empty() && requested_branch != repo.default_branch {
        state
            .store
            .push_approval_root(repo.id)
            .await
            .map_err(|error| {
                eprintln!("repository approval root unavailable: {error:#}");
                api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "could not verify the default branch policy",
                )
            })?
    } else {
        None
    };
    let _approval = if let Some(root) = approval_root {
        Some(
            forged_git::lock_repository_approval_policy(state.repositories(), root, LOCK_TIMEOUT)
                .await
                .map_err(|_| {
                    api_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "could not lock organization approval policy",
                    )
                })?,
        )
    } else {
        None
    };
    let updated = state
        .store
        .update_repository_settings(
            &repo,
            &actor,
            body.description.as_deref().unwrap_or_default(),
            body.is_private.unwrap_or_default(),
            requested_branch,
            approval_root,
        )
        .await
        .map_err(mutation_error)?
        .ok_or_else(|| {
            api_error(
                StatusCode::CONFLICT,
                "the default branch is governed by an organization approval rule",
            )
        })?;
    Ok(private_response(Json(updated).into_response()))
}

#[derive(Default, Deserialize)]
struct ArchiveRequest {
    archived: Option<bool>,
}

async fn archive(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor) = authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let body = read_json::<Option<ArchiveRequest>>(request, SETTINGS_BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let _queue = lock_write_policy(&state, repo.id).await?;
    let _location = lock_location(&state, repo.id).await?;
    let updated = state
        .store
        .set_repository_archived(&repo, &actor, body.archived.unwrap_or_default())
        .await
        .map_err(mutation_error)?;
    Ok(private_response(Json(updated).into_response()))
}

async fn delete(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor) = authorize_admin_write(&state, request.headers(), &owner, &name).await?;
    let hard = request.uri().query().is_some_and(|query| {
        url::form_urlencoded::parse(query.as_bytes())
            .find(|(key, _)| key == "hard")
            .is_some_and(|(_, value)| value == "1")
    });
    if hard && !actor.is_admin {
        return Err(hard_admin_only());
    }
    let audit = AuditMetadata::from_request(&request);
    let queue = lock_write_policy(&state, repo.id).await?;
    let location = lock_location(&state, repo.id).await?;
    if forged_git::repository_transfer_pending(state.repositories(), repo.id).map_err(|error| {
        eprintln!("could not check repository transfer status: {error:#}");
        deletion_unavailable()
    })? {
        return Err(api_error(
            StatusCode::CONFLICT,
            "a previous repository transfer requires recovery",
        ));
    }
    if hard {
        let tasks = state.uploads.clone().ok_or_else(deletion_unavailable)?;
        let root = state.repositories().to_owned();
        // The filesystem move and database commit must finish on client disconnect.
        tasks
            .spawn(async move {
                let (_queue, _location) = (queue, location);
                hard_delete(state.store, root, repo, actor, audit).await
            })
            .await
            .map_err(|error| {
                eprintln!("repository deletion task failed: {error}");
                deletion_unavailable()
            })??;
    } else {
        forged_git::selected_repository(state.repositories(), repo.id, &repo.namespace, &repo.name)
            .map_err(|error| {
                eprintln!("could not resolve repository placement: {error:#}");
                deletion_unavailable()
            })?;
        state
            .store
            .soft_delete_repository(&repo, &audit.for_actor(&actor))
            .await
            .map_err(mutation_error)?;
    }
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn restore_repository(
    State(state): State<RepositoryState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let (actor, method, id) = authorize_restore(&state, request.headers(), &id).await?;
    let credential = method
        .account(request.headers())
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    let _queue = lock_write_policy(&state, id).await?;
    let _location = lock_location(&state, id).await?;
    let audit = AuditMetadata::from_request(&request);
    let restored = state
        .store
        .restore_repository_from_trash(id, &audit.for_actor(&actor), credential, |owner, name| {
            verify_trash_repository(state.repositories(), id, owner, name)
        })
        .await
        .map_err(|error| match error {
            PipelineControlError::Forbidden => site_admin_only(),
            PipelineControlError::RepositoryChanged => repository_recovery_required(),
            error => mutation_error(error),
        })?;
    if !restored {
        return Err(api_error(StatusCode::BAD_REQUEST, "not found"));
    }
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn restore_account(
    State(state): State<RepositoryState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let (actor, method, id) = authorize_restore(&state, request.headers(), &id).await?;
    let credential = method
        .account(request.headers())
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    let account = state
        .store
        .trashed_storage_account(id, actor.id, credential)
        .await
        .map_err(account_restore_error)?
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "not found"))?;

    // Match other repository writes and take every policy lock before location locks.
    let mut policies = Vec::with_capacity(account.repositories.len());
    let mut locations = Vec::with_capacity(account.repositories.len());
    for repo in &account.repositories {
        policies.push(lock_write_policy(&state, repo.id).await?);
    }
    for repo in &account.repositories {
        locations.push(lock_location(&state, repo.id).await?);
        verify_trash_repository(state.repositories(), repo.id, &repo.owner, &repo.name)
            .map_err(|_| repository_recovery_required())?;
    }

    let audit = AuditMetadata::from_request(&request);
    let context = LoginContext {
        ip: &audit.ip,
        user_agent: &audit.user_agent,
    };
    let credential = method
        .account(request.headers())
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    state
        .store
        .restore_storage_account(id, actor.id, credential, context, &account)
        .await
        .map_err(account_restore_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn authorize_restore(
    state: &RepositoryState,
    headers: &HeaderMap,
    id: &str,
) -> Result<(Identity, write_auth::Credential, i64), Response> {
    let (actor, method) = identify(state, headers).await?;
    if !actor.is_admin {
        return Err(site_admin_only());
    }
    write_auth::require_mutation(&state.store, &actor, method, headers).await?;
    let id = id
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "bad id"))?;
    Ok((actor, method, id))
}

fn verify_trash_repository(root: &FsPath, id: i64, owner: &str, name: &str) -> anyhow::Result<()> {
    verify_repository_files(root, id, owner, name).inspect_err(|error| {
        eprintln!("repository {id} restore requires recovery: {error:#}");
    })
}

fn account_restore_error(error: StorageAdminError) -> Response {
    match error {
        StorageAdminError::Forbidden => site_admin_only(),
        StorageAdminError::Conflict => {
            api_error(StatusCode::CONFLICT, "trash changed; reload and retry")
        }
        StorageAdminError::NotFound => api_error(StatusCode::BAD_REQUEST, "not found"),
        StorageAdminError::InvalidQuota => {
            api_error(StatusCode::BAD_REQUEST, "quota must be nonnegative")
        }
        StorageAdminError::Database(error) => {
            eprintln!("account restore unavailable: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "account restore unavailable",
            )
        }
    }
}

fn site_admin_only() -> Response {
    api_error(StatusCode::FORBIDDEN, "site admin only")
}

fn repository_recovery_required() -> Response {
    api_error(StatusCode::CONFLICT, "repository files require recovery")
}

pub(super) async fn lock_location(state: &RepositoryState, id: i64) -> Result<File, Response> {
    let root = state.repositories().to_owned();
    tokio::task::spawn_blocking(move || {
        forged_git::lock_repository_location(&root, id, LOCK_TIMEOUT)
    })
    .await
    .ok()
    .and_then(Result::ok)
    .ok_or_else(|| api_error(StatusCode::CONFLICT, REPO_LOCATION_BUSY))
}

async fn hard_delete(
    store: Store,
    root: PathBuf,
    repo: ReadableRepository,
    actor: Identity,
    audit: AuditMetadata,
) -> Result<(), Response> {
    let pending = store
        .prepare_hard_repository_deletion(&repo, &audit.for_actor(&actor))
        .await
        .map_err(|error| match error {
            PipelineControlError::Forbidden => hard_admin_only(),
            error => mutation_error(error),
        })?;
    let id = repo.id;
    let outcome = delete_pending(&store, &root, id, &repo.namespace, &repo.name, pending)
        .await
        .map_err(|error| {
            eprintln!("repository {id} deletion failed: {error:#}");
            deletion_unavailable()
        })?;
    if let DeletionOutcome::CleanupRequired(error) = outcome {
        eprintln!("repository {id} cleanup failed: {error:#}");
    }
    Ok(())
}

fn hard_admin_only() -> Response {
    api_error(StatusCode::FORBIDDEN, "?hard=1 requires admin")
}

fn deletion_unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "could not delete repository",
    )
}

pub(super) struct AuditMetadata {
    ip: String,
    user_agent: String,
}

impl AuditMetadata {
    pub(super) fn from_request(request: &Request) -> Self {
        Self {
            ip: request
                .extensions()
                .get::<ConnectInfo<SocketAddr>>()
                .map(|ConnectInfo(peer)| peer.ip().to_string())
                .unwrap_or_default(),
            user_agent: request
                .headers()
                .get(header::USER_AGENT)
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
        }
    }

    pub(super) fn for_actor<'a>(&'a self, actor: &'a Identity) -> CiRequestContext<'a> {
        CiRequestContext {
            actor,
            ip: &self.ip,
            user_agent: &self.user_agent,
        }
    }
}
