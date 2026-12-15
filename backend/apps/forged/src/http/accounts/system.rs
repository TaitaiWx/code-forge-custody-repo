use std::time::{Duration, Instant};

use axum::{
    Json, Router,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::{AccountCredential, StorageAdminError};
use serde::Deserialize;
use serde_json::json;

use super::{AccountState, admin_only, site_admin, unauthorized, unavailable};
use crate::{
    http::{api_error, private_response},
    system_observability::{STORAGE_CACHE_TTL, collect_host, logs, sqlite_size},
};

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/system/stats", get(stats))
        .route("/api/admin/system/storage", get(storage))
        .route("/api/admin/system/queues", get(queues))
        .route("/api/admin/system/services", get(services))
        .route("/api/admin/system/logs", get(recent_logs))
        .route("/api/admin/system/config", get(config))
}

async fn stats(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = current_admin(&state, &headers).await?;
    let mut usage = {
        let mut cache = state.observability.usage.lock().await;
        if let Some((_, value)) = cache
            .as_ref()
            .filter(|(at, _)| at.elapsed() < STORAGE_CACHE_TTL)
        {
            state
                .store
                .recheck_storage_admin(actor, credential)
                .await
                .map_err(system_error)?;
            value.clone()
        } else {
            let usage = state
                .store
                .system_storage_usage(actor, credential)
                .await
                .map_err(system_error)?;
            *cache = Some((Instant::now(), usage.clone()));
            usage
        }
    };
    let root = state.config.repos_dir();
    let sqlite = (!state.config.uses_postgres()).then(|| state.config.db_path());
    let (host, local_db_size) = tokio::task::spawn_blocking(move || {
        (collect_host(&root), sqlite.as_deref().and_then(sqlite_size))
    })
    .await
    .map_err(|error| unavailable(error.into()))?;
    usage.db_size_bytes = usage.db_size_bytes.or(local_db_size);
    Ok(private_response(
        Json(state.observability.stats(host, usage)).into_response(),
    ))
}

async fn storage(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = current_admin(&state, &headers).await?;
    let mut cache = state.observability.repositories.lock().await;
    let value = if let Some((_, value)) = cache
        .as_ref()
        .filter(|(at, _)| at.elapsed() < STORAGE_CACHE_TTL)
    {
        state
            .store
            .recheck_storage_admin(actor, credential)
            .await
            .map_err(system_error)?;
        value.clone()
    } else {
        let value = state
            .store
            .system_repository_sizes(actor, credential)
            .await
            .map_err(system_error)?;
        *cache = Some((Instant::now(), value.clone()));
        value
    };
    Ok(private_response(Json(value).into_response()))
}

async fn queues(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = current_admin(&state, &headers).await?;
    let data = state
        .store
        .system_queues(actor, credential)
        .await
        .map_err(system_error)?;
    Ok(private_response(Json(data).into_response()))
}

async fn services(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let (binaries, database) = tokio::join!(
        tokio::task::spawn_blocking(|| (
            forged::health::executable_in_path("git"),
            forged::health::executable_in_path("docker"),
        )),
        tokio::time::timeout(Duration::from_secs(3), state.store.probe()),
    );
    let (git, docker) = binaries.map_err(|error| unavailable(error.into()))?;
    Ok(private_response(
        Json(json!({
            "http_addr": state.config.http_addr,
            "ssh_addr": state.config.ssh_addr,
            "git": git,
            "docker": docker,
            "db_open": matches!(database, Ok(Ok(_))),
            "smtp_enabled": state.mailer.current(&state.store).await.is_ok_and(|value|value.is_some()),
            "ai_enabled": state.ai.is_some(),
            "ai_model": state.ai.as_ref().map_or("", crate::ai::Provider::model),
        }))
        .into_response(),
    ))
}

#[derive(Default, Deserialize)]
struct LogsQuery {
    limit: Option<String>,
    since: Option<String>,
}

async fn recent_logs(
    State(state): State<AccountState>,
    Query(query): Query<LogsQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let limit = query
        .limit
        .and_then(|limit| limit.parse::<usize>().ok())
        .filter(|limit| (1..=500).contains(limit))
        .unwrap_or(200);
    let since = query
        .since
        .and_then(|since| since.parse::<u64>().ok())
        .unwrap_or(0);
    Ok(private_response(
        Json(logs::recent(since, limit)).into_response(),
    ))
}

async fn config(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let config = &state.config;
    let token = tokio::fs::metadata(config.internal_token_path())
        .await
        .is_ok_and(|metadata| metadata.is_file());
    let database = if config.uses_postgres() {
        "postgres"
    } else {
        "sqlite"
    };
    let db_path = if config.uses_postgres() {
        String::new()
    } else {
        config.db_path().display().to_string()
    };
    Ok(private_response(
        Json(json!({
            "data_dir": config.data_dir.display().to_string(),
            "database": database,
            "db_path": db_path,
            "repos_dir": config.repos_dir().display().to_string(),
            "artifacts_dir": config.artifacts_dir().display().to_string(),
            "assets_dir": config.release_assets_dir().display().to_string(),
            "backups_dir": config.backups_dir().display().to_string(),
            "http_addr": config.http_addr,
            "ssh_addr": config.ssh_addr,
            "rate_limit_rps": config.rate_limit_rps,
            "rate_limit_burst": config.rate_limit_burst,
            "internal_token_set": token,
            "secret_key_set": token,
            "ai_configured": !config.ai_api_key.is_empty(),
            "smtp_configured": state.mailer.current(&state.store).await.is_ok_and(|value|value.is_some()),
        }))
        .into_response(),
    ))
}

async fn current_admin<'a>(
    state: &AccountState,
    headers: &'a HeaderMap,
) -> Result<(i64, AccountCredential<'a>), Response> {
    let (actor, method) = site_admin(state, headers).await?;
    let credential = method.account(headers).ok_or_else(unauthorized)?;
    Ok((actor.id, credential))
}

fn system_error(error: StorageAdminError) -> Response {
    match error {
        StorageAdminError::Forbidden => admin_only(),
        StorageAdminError::Database(error) => unavailable(error),
        _ => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "system information unavailable",
        ),
    }
}
