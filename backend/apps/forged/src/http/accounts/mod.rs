mod admin_directory;
mod admin_users;
mod ai_diagnostics;
mod alerts;
mod audit;
mod audit_sinks;
mod backups;
mod browser_credentials;
mod credentials;
mod gpg_keys;
mod identity_links;
mod login;
mod mail_diagnostics;
mod oidc;
mod passkeys;
mod profile;
mod recovery;
mod request;
mod saml;
mod saved_replies;
mod setup;
mod site_settings;
mod sso_admin;
mod storage_admin;
mod system;
mod totp;
mod totp_settings;

use std::{sync::Arc, time::Duration};

use axum::{
    Json, Router,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use forged_store::{BrowserSession, Identity, Store};
use tokio_util::task::TaskTracker;

use crate::{
    Config,
    ldap::Directory,
    mail::Mailer,
    mail_tasks::{MailDelivery, MailTasks},
    oidc::Oidc,
    passkey::Passkeys,
    saml::SamlService,
};

use super::{
    api_error,
    authentication::{AuthError, Authentication},
    private_response,
    rate_limit::IpRateLimiter,
    security_headers, write_auth,
};
use request::{RequestLoginContext, public_attempt};

#[derive(Clone)]
struct AccountState {
    store: Store,
    config: Arc<Config>,
    authentication: Authentication,
    transport: write_auth::BrowserTransport,
    attempts: Arc<IpRateLimiter>,
    ldap: Result<Option<Arc<Directory>>, ()>,
    oidc: Option<Arc<Oidc>>,
    saml: Option<Arc<SamlService>>,
    passkeys: Option<Arc<Passkeys>>,
    mailer: Option<Arc<Mailer>>,
    mail_tasks: MailTasks,
    mail_base: url::Url,
    activity_exports: Arc<tokio::sync::Semaphore>,
    backup_checks: Arc<tokio::sync::Semaphore>,
    uploads: Option<TaskTracker>,
    observability: Arc<crate::system_observability::SystemObservability>,
    ai: Option<crate::ai::Provider>,
}

pub(super) fn router(
    store: Store,
    config: &Config,
    authentication: Authentication,
    mail: MailDelivery,
    uploads: Option<TaskTracker>,
    ai: Option<crate::ai::Provider>,
) -> Router {
    let config_shared = Arc::new(config.clone());
    let state = AccountState {
        activity_exports: Arc::new(tokio::sync::Semaphore::new(2)),
        backup_checks: Arc::new(tokio::sync::Semaphore::new(1)),
        observability: Arc::new(crate::system_observability::SystemObservability::new()),
        passkeys: Passkeys::configure(&config.public_url).map(Arc::new),
        oidc: Oidc::new(store.clone(), config)
            .map(Arc::new)
            .map_err(|_| eprintln!("OIDC HTTP client unavailable"))
            .ok(),
        saml: SamlService::new(store.clone(), config_shared.clone())
            .map(Arc::new)
            .map_err(|_| eprintln!("SAML HTTP client unavailable"))
            .ok(),
        store,
        config: config_shared,
        transport: write_auth::BrowserTransport::new(config),
        authentication,
        attempts: Arc::new(IpRateLimiter::new(
            config.rate_limit_rps,
            config.rate_limit_burst,
        )),
        ldap: Directory::configure(config)
            .map_err(|error| eprintln!("LDAP configuration unavailable: {error:#}")),
        mailer: mail.mailer,
        mail_tasks: mail.tasks,
        mail_base: super::public_urls::mail_base(config),
        uploads,
        ai,
    };
    login::router()
        .merge(oidc::router())
        .merge(saml::router())
        .merge(identity_links::router())
        .merge(passkeys::router())
        .merge(setup::router())
        .merge(totp::router())
        .merge(totp_settings::router())
        .merge(credentials::router())
        .merge(profile::router())
        .merge(saved_replies::router())
        .merge(gpg_keys::router())
        .merge(recovery::router())
        .merge(mail_diagnostics::router())
        .merge(site_settings::router())
        .merge(admin_directory::router())
        .merge(admin_users::router())
        .merge(alerts::router())
        .merge(sso_admin::router())
        .merge(storage_admin::router())
        .merge(system::router())
        .merge(audit::router())
        .merge(audit_sinks::router())
        .merge(ai_diagnostics::router())
        .merge(backups::router())
        .layer(axum::middleware::map_response(security_headers))
        .with_state(state)
}

async fn authorize(state: &AccountState, headers: &HeaderMap) -> Result<Identity, Response> {
    write_auth::identify(&state.store, headers)
        .await?
        .map(|(actor, _)| actor)
        .ok_or_else(unauthorized)
}

async fn authorize_write(state: &AccountState, headers: &HeaderMap) -> Result<Identity, Response> {
    let (actor, credential) = write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(unauthorized)?;
    write_auth::require_mutation(&state.store, &actor, credential, headers).await?;
    Ok(actor)
}

async fn site_admin(
    state: &AccountState,
    headers: &HeaderMap,
) -> Result<(Identity, write_auth::Credential), Response> {
    let (actor, credential) = write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(unauthorized)?;
    if !actor.is_admin {
        return Err(admin_only());
    }
    Ok((actor, credential))
}

fn admin_only() -> Response {
    api_error(StatusCode::FORBIDDEN, "site admin only")
}

fn session_response(
    headers: &HeaderMap,
    context: &RequestLoginContext,
    session: BrowserSession,
) -> Result<Response, Response> {
    let expires = session.expires_at.strftime("%a, %d %b %Y %H:%M:%S GMT");
    let cookie = session_cookie(
        &session.token,
        &format!("Expires={expires}"),
        context.secure,
    )?;
    let user = &session.identity;
    let response = Json(serde_json::json!({
        "id": user.id,
        "username": user.username,
        "email": user.email,
        "is_admin": user.is_admin,
        "email_verified": user.email_verified()
    }))
    .into_response();
    let mut response =
        write_auth::seed_browser_cookie(headers, context.secure, private_response(response))?;
    response.headers_mut().append(header::SET_COOKIE, cookie);
    Ok(response)
}

fn session_cookie(token: &str, lifetime: &str, secure: bool) -> Result<HeaderValue, Response> {
    let name = write_auth::SESSION_COOKIE;
    let secure = if secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{name}={token}; Path=/; {lifetime}; HttpOnly; SameSite=Lax{secure}"
    ))
    .map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not issue session cookie",
        )
    })
}

fn auth_error(error: AuthError) -> Response {
    match error {
        AuthError::Busy => retry(StatusCode::SERVICE_UNAVAILABLE, "authentication is busy"),
        AuthError::Unavailable(error) => unavailable(error),
    }
}

fn retry(status: StatusCode, message: &'static str) -> Response {
    let mut response = api_error(status, message);
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
    response
}

fn unavailable(error: anyhow::Error) -> Response {
    eprintln!("account service unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "account service unavailable",
    )
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "unauthorized")
}

pub(crate) async fn expire(store: Store, stop: tokio_util::sync::CancellationToken) {
    let mut tick = tokio::time::interval(Duration::from_secs(30 * 60));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = stop.cancelled() => break,
            _ = tick.tick() => {},
        }
        tokio::select! {
            _ = stop.cancelled() => break,
            result = store.purge_expired_browser_auth() => {
                if let Err(error) = result {
                    eprintln!("browser credential cleanup unavailable: {error:#}");
                }
            }
        }
    }
}
