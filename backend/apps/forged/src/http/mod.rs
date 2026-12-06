mod accounts;
mod ai;
mod api;
mod apidocs;
mod archives;
mod authentication;
mod browse;
mod ci_cache_blob;
mod ci_controls;
mod ci_read;
mod commit_signatures;
mod git_changes;
mod git_routes;
mod issues;
mod lfs;
mod lfs_upload;
mod local_download;
mod mcp;
mod mention_mail;
mod notifications;
mod org_resources;
mod organizations;
mod payloads;
mod profiles;
mod public_urls;
mod pull_requests;
mod rate_limit;
mod receive;
mod registry;
mod releases;
mod repo_management;
mod repository;
mod repository_activity;
mod repository_diffs;
mod repository_insights;
mod repository_topics;
pub(crate) mod runner;
mod search;
mod service_catalog;
mod ssh_keys;
mod stars;
mod templates;
mod transport;
mod watches;
mod web;
mod write_auth;
pub(crate) use accounts::expire as expire_browser_auth;
pub(crate) use org_resources::run_usage_maintenance;
pub(crate) use pull_requests::run_auto_merge;
pub(crate) use pull_requests::run_merge_queue;
pub(crate) use registry::{maintain_registry, try_storage_maintenance_lock};
pub(crate) use releases::recover_release_assets;
pub(crate) use repo_management::recover_repository_imports;
pub(crate) use web::has_frontend;
pub(crate) use write_auth::{BrowserTransport, bootstrap_health_csrf};

use axum::{
    Json, Router,
    body::to_bytes,
    extract::Request,
    http::{StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_store::Store;

use crate::{Config, git_receive::ReceiveSettings, mail_tasks::MailDelivery};
use repository::RepositoryState;

pub(crate) fn router(
    store: Store,
    config: &Config,
    s3: Option<forged_objectstore::S3>,
    uploads: Option<tokio_util::task::TaskTracker>,
    receive: Option<std::sync::Arc<ReceiveSettings>>,
    ci_writes: bool,
    mail: MailDelivery,
    layout: forged_git::RepositoryLayout,
) -> Router {
    let account_writes = receive.is_some();
    let mut search_api = search::router()
        .merge(profiles::router())
        .merge(repository_topics::discovery_router());
    if account_writes {
        search_api = search_api.merge(mcp::router(config));
    }
    let mut router = api::router()
        .merge(apidocs::router())
        .merge(commit_signatures::router())
        .merge(search_api)
        .merge(ci_read::router(config))
        .merge(ci_controls::cache_router(ci_writes))
        .merge(git_routes::router())
        .merge(repo_management::tag_router(account_writes))
        .merge(repo_management::secret_history_router(account_writes))
        .merge(payloads::router())
        .merge(issues::router(account_writes))
        .merge(notifications::router(account_writes))
        .merge(org_resources::router(account_writes))
        .merge(organizations::router(account_writes))
        .merge(watches::router(account_writes))
        .merge(repository_activity::router())
        .merge(repository_diffs::router())
        .merge(repository_insights::router(account_writes))
        .merge(repository_topics::router(account_writes))
        .merge(stars::router(account_writes))
        .merge(service_catalog::router(account_writes))
        .merge(templates::router())
        .merge(releases::router(account_writes))
        .merge(registry::router(account_writes))
        .merge(pull_requests::router(account_writes));
    if account_writes {
        router = router
            .merge(ai::router())
            .merge(ssh_keys::router())
            .merge(repo_management::router());
    }
    if ci_writes {
        router = router.merge(ci_controls::router());
    }
    let mut state = RepositoryState::new(store, config, s3, uploads, receive, mail.clone());
    state.new_repository_layout = layout;
    let rate_limit_store = state.store.clone();
    let mut router = router
        .fallback(web::fallback)
        .layer(axum::middleware::map_response(security_headers))
        .with_state(state.clone());
    if account_writes {
        router = router.merge(accounts::router(
            state.store,
            config,
            state.authentication,
            mail,
            state.uploads,
            state.ai,
        ));
    }
    if ci_writes {
        router = router.merge(runner::management_router(rate_limit_store.clone(), config));
    }
    rate_limit::protect(router, config, rate_limit_store)
}

async fn security_headers(mut response: Response) -> Response {
    for (name, value) in [
        (header::X_CONTENT_TYPE_OPTIONS, "nosniff"),
        (header::X_FRAME_OPTIONS, "DENY"),
        (header::REFERRER_POLICY, "no-referrer-when-downgrade"),
    ] {
        response
            .headers_mut()
            .entry(name)
            .or_insert(axum::http::HeaderValue::from_static(value));
    }
    response
}

fn private_response(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("private, no-store"),
    );
    response
}

fn repository_error(status: StatusCode, message: &'static str, git: bool) -> Response {
    if git {
        git_error(status, message)
    } else {
        api_error(status, message)
    }
}

fn api_error(status: StatusCode, message: &'static str) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "private, no-store")],
        Json(serde_json::json!({ "error": message })),
    )
        .into_response()
}

fn git_error(status: StatusCode, message: &'static str) -> Response {
    let mut response = (
        status,
        [(header::CACHE_CONTROL, "private, no-store")],
        format!("{message}\n"),
    )
        .into_response();
    if status == StatusCode::UNAUTHORIZED {
        response.headers_mut().insert(
            header::WWW_AUTHENTICATE,
            axum::http::HeaderValue::from_static("Basic realm=\"forged\""),
        );
    }
    response
}

fn writes_unavailable() -> Response {
    git_error(
        StatusCode::NOT_IMPLEMENTED,
        "writes are unavailable on this endpoint",
    )
}

async fn read_json<T: serde::de::DeserializeOwned>(
    request: Request,
    limit: usize,
) -> Result<T, Response> {
    let invalid = || api_error(StatusCode::BAD_REQUEST, "invalid JSON");
    let body = to_bytes(request.into_body(), limit)
        .await
        .map_err(|_| invalid())?;
    serde_json::from_slice(&body).map_err(|_| invalid())
}

fn discussion_mentions(body: &str) -> Vec<String> {
    static PATTERN: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
        regex::Regex::new(r"(?:^|[^a-zA-Z0-9_])@([a-zA-Z][a-zA-Z0-9_-]{0,40})(?-u:\b)")
            .expect("valid mention pattern")
    });
    let mut unique = std::collections::HashSet::new();
    PATTERN
        .captures_iter(body)
        .map(|capture| capture[1].to_ascii_lowercase())
        .filter(|name| unique.insert(name.clone()))
        .collect()
}
