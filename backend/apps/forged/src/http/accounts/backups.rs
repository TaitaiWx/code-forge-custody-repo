use std::{fmt::Display, path::Path as FsPath, sync::Arc, time::UNIX_EPOCH};

use axum::{
    Extension, Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use forged_store::{Identity, StorageAdminError};
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use super::{
    AccountState, admin_only,
    request::{RequestLoginContext, login_context},
    site_admin, unauthorized,
};
use crate::{
    backup::{
        catalog::{BackupDirectory, BackupFile, archives, open_backup, safe_archive_name},
        scheduler::Snapshotter,
    },
    http::{api_error, local_download, payloads::attachment, private_response, write_auth},
};

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/system/backups", get(list).post(create))
        .route("/api/admin/system/backups/prune", post(prune))
        .route("/api/admin/system/backups/{file}", delete(remove))
        .route("/api/admin/system/backups/{file}/download", get(download))
}

#[derive(Default, Deserialize)]
struct ListQuery {
    verify: Option<String>,
}

#[derive(Default, Deserialize)]
struct PruneQuery {
    keep: Option<String>,
}

#[derive(Serialize)]
struct BackupRecord {
    name: String,
    bytes: i64,
    entries: usize,
    created_at: Timestamp,
    encrypted: bool,
    healthy: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    error: Option<String>,
}

impl TryFrom<BackupFile> for BackupRecord {
    type Error = jiff::Error;
    fn try_from(file: BackupFile) -> Result<Self, Self::Error> {
        Ok(Self {
            encrypted: file.name.ends_with(".enc"),
            name: file.name,
            bytes: file.bytes,
            entries: 0,
            created_at: file.modified.try_into()?,
            healthy: true,
            error: None,
        })
    }
}

async fn list(
    State(state): State<AccountState>,
    Query(query): Query<ListQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, method) = site_admin(&state, &headers).await?;
    let verify = query.verify.as_deref() == Some("1");
    let permit = if verify {
        Some(
            Arc::clone(&state.backup_checks)
                .try_acquire_owned()
                .map_err(|_| backup_busy())?,
        )
    } else {
        None
    };
    let config = state.config.clone();
    let files = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        list_archives(
            &config.backups_dir(),
            config.backup_passphrase.as_bytes(),
            verify,
        )
    })
    .await
    .map_err(backup_unavailable)?
    .map_err(backup_unavailable)?;
    recheck_admin(&state, &actor, method, &headers).await?;
    Ok(private_response(Json(files).into_response()))
}

fn list_archives(
    root: &FsPath,
    passphrase: &[u8],
    verify: bool,
) -> anyhow::Result<Vec<BackupRecord>> {
    let files = archives(root)?;
    let mut records = Vec::with_capacity(files.len());
    for file in files {
        let mut record = BackupRecord::try_from(file)?;
        if verify {
            let result = open_backup(root, &record.name)
                .and_then(|file| {
                    file.ok_or_else(|| anyhow::anyhow!("backup archive is unavailable"))
                })
                .and_then(|(file, info)| {
                    anyhow::ensure!(
                        info.bytes == record.bytes
                            && Timestamp::try_from(info.modified)? == record.created_at,
                        "backup archive changed during verification"
                    );
                    forged_backup::verify_backup(file, passphrase)
                });
            match result {
                Ok(entries) => record.entries = entries,
                Err(error) => {
                    record.healthy = false;
                    record.error = Some(format!("{error:#}"));
                }
            }
        }
        records.push(record);
    }
    Ok(records)
}

async fn download(
    State(state): State<AccountState>,
    Path(name): Path<String>,
    method: Method,
    mut headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, auth) = site_admin(&state, &headers).await?;
    validate_name(&name)?;
    let root = state.config.backups_dir();
    let (file, metadata) = tokio::task::spawn_blocking(move || open_backup(&root, &name))
        .await
        .map_err(backup_unavailable)?
        .map_err(backup_unavailable)?
        .ok_or_else(backup_missing)?;
    recheck_admin(&state, &actor, auth, &headers).await?;
    let modified = Timestamp::try_from(metadata.modified)
        .map_err(backup_unavailable)?
        .strftime("%a, %d %b %Y %H:%M:%S GMT")
        .to_string();
    let stamp = metadata
        .modified
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let tag = format!("\"{:x}-{stamp:x}\"", metadata.bytes);
    if let Some(validator) = headers.get(header::IF_RANGE)
        && !validator
            .to_str()
            .is_ok_and(|value| value == tag || value == modified)
    {
        headers.remove(header::RANGE);
    }
    let content_type = if metadata.name.ends_with(".enc") {
        "application/octet-stream"
    } else {
        "application/gzip"
    };
    let mut response = local_download::stream(
        tokio::fs::File::from_std(file),
        metadata.bytes as u64,
        &method,
        &headers,
        content_type,
    )
    .await
    .map_err(backup_unavailable)?;
    let response_headers = response.headers_mut();
    response_headers.insert(header::CONTENT_DISPOSITION, attachment(&metadata.name));
    response_headers.insert(
        header::ETAG,
        HeaderValue::from_str(&tag).expect("numeric backup validator"),
    );
    if let Ok(value) = HeaderValue::from_str(&modified) {
        response_headers.insert(header::LAST_MODIFIED, value);
    }
    Ok(response)
}

enum BackupChange {
    Create(CancellationToken),
    Delete(String),
    Prune(usize),
}

async fn create(
    State(state): State<AccountState>,
    Extension(stop): Extension<CancellationToken>,
    request: Request,
) -> Result<Response, Response> {
    change(state, request, BackupChange::Create(stop)).await
}

async fn remove(
    State(state): State<AccountState>,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    validate_name(&name)?;
    change(state, request, BackupChange::Delete(name)).await
}

async fn prune(
    State(state): State<AccountState>,
    Query(query): Query<PruneQuery>,
    request: Request,
) -> Result<Response, Response> {
    let keep = query
        .keep
        .and_then(|keep| keep.parse::<usize>().ok())
        .filter(|keep| *keep > 0)
        .unwrap_or(7);
    change(state, request, BackupChange::Prune(keep)).await
}

async fn change(
    state: AccountState,
    request: Request,
    change: BackupChange,
) -> Result<Response, Response> {
    let context = login_context(&state, &request);
    let headers = request.into_parts().0.headers;
    let (actor, method) = site_admin(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let tasks = state.uploads.clone().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "backup changes are unavailable",
        )
    })?;
    tasks
        .spawn(async move {
            let path = state.config.backups_dir();
            let volume = tokio::task::spawn_blocking(move || BackupDirectory::try_write(&path))
                .await
                .map_err(backup_unavailable)?
                .map_err(backup_unavailable)?
                .ok_or_else(backup_busy)?;
            recheck_admin(&state, &actor, method, &headers).await?;
            apply_change(&state, actor, context, volume, change).await
        })
        .await
        .map_err(backup_unavailable)?
}

async fn apply_change(
    state: &AccountState,
    actor: Identity,
    context: RequestLoginContext,
    volume: BackupDirectory,
    change: BackupChange,
) -> Result<Response, Response> {
    let (response, action, target, detail): (_, _, _, Option<Value>) = match change {
        BackupChange::Create(stop) => {
            let backup = Snapshotter::configure(&state.config)
                .map_err(backup_unavailable)?
                .create(volume, None, stop)
                .await
                .map_err(backup_unavailable)?;
            let record = BackupRecord::try_from(backup).map_err(backup_unavailable)?;
            let target = record.name.clone();
            let detail = json!({"bytes": record.bytes, "encrypted": record.encrypted});
            (
                (StatusCode::CREATED, Json(record)).into_response(),
                "backup.create",
                target,
                Some(detail),
            )
        }
        BackupChange::Delete(name) => {
            let target = name.clone();
            let deleted = tokio::task::spawn_blocking(move || volume.delete(&name))
                .await
                .map_err(backup_unavailable)?
                .map_err(backup_unavailable)?;
            if !deleted {
                return Err(backup_missing());
            }
            (
                StatusCode::NO_CONTENT.into_response(),
                "backup.delete",
                target,
                None,
            )
        }
        BackupChange::Prune(keep) => {
            let removed = tokio::task::spawn_blocking(move || volume.prune(keep))
                .await
                .map_err(backup_unavailable)?
                .map_err(backup_unavailable)?;
            let detail = json!({"removed": removed.len(), "keep": keep});
            (
                Json(json!({"removed": removed, "kept": keep})).into_response(),
                "backup.prune",
                String::new(),
                Some(detail),
            )
        }
    };
    if let Err(error) = state
        .store
        .record_system_audit(
            &actor,
            context.as_context(),
            action,
            &target,
            detail.as_ref(),
        )
        .await
    {
        eprintln!("backup operation {action} could not be recorded in the audit log: {error:#}");
    }
    Ok(private_response(response))
}

async fn recheck_admin(
    state: &AccountState,
    actor: &Identity,
    method: write_auth::Credential,
    headers: &HeaderMap,
) -> Result<(), Response> {
    let credential = method.account(headers).ok_or_else(unauthorized)?;
    state
        .store
        .recheck_storage_admin(actor.id, credential)
        .await
        .map_err(|error| match error {
            StorageAdminError::Forbidden => admin_only(),
            error => backup_unavailable(format_args!("{error:?}")),
        })
}

fn validate_name(name: &str) -> Result<(), Response> {
    if safe_archive_name(name) {
        Ok(())
    } else {
        Err(api_error(StatusCode::BAD_REQUEST, "invalid backup name"))
    }
}

fn backup_busy() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "another backup operation is in progress",
    )
}

fn backup_missing() -> Response {
    api_error(StatusCode::NOT_FOUND, "backup archive not found")
}

fn backup_unavailable(error: impl Display) -> Response {
    eprintln!("backup operation unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "backup storage unavailable",
    )
}
