use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use serde::Deserialize;
use serde_json::json;

use crate::{ci_secret_crypto, mail::SmtpSettings};

use super::super::{api_error, private_response};
use super::{
    AccountState, authorize_write, request::login_context, site_admin, unauthorized, unavailable,
};
use crate::http::{read_json, write_auth};

const BODY_LIMIT: usize = 16 * 1024;
const TEST_SUBJECT: &str = "[forged] SMTP test";
const TEST_BODY: &str = "This is a test email from forged. If you received it, SMTP is configured correctly.\n\n-- forged";

#[derive(Default, Deserialize)]
struct TestSmtpRequest {
    to: Option<String>,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/test-smtp", post(test_smtp))
        .route("/api/admin/smtp", get(settings).put(save))
}

async fn test_smtp(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let actor = authorize_write(&state, &headers).await?;
    if !actor.is_admin {
        return Err(api_error(StatusCode::FORBIDDEN, "site admin only"));
    }
    let mailer = state
        .mailer
        .current(&state.store)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "SMTP not configured"))?;
    let invalid_json = || api_error(StatusCode::BAD_REQUEST, "invalid JSON");
    let body = to_bytes(request.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| invalid_json())?;
    let input = if body.iter().all(u8::is_ascii_whitespace) {
        TestSmtpRequest::default()
    } else {
        serde_json::from_slice::<Option<TestSmtpRequest>>(&body)
            .map_err(|_| invalid_json())?
            .unwrap_or_default()
    };

    let send_failed = || api_error(StatusCode::BAD_GATEWAY, "SMTP delivery failed");
    let requested = input.to.as_deref().unwrap_or_default();
    if requested.contains(char::is_control) {
        return Err(send_failed());
    }
    let to = requested.trim();
    let actor = authorize_write(&state, &headers).await?;
    if !actor.is_admin {
        return Err(api_error(StatusCode::FORBIDDEN, "site admin only"));
    }
    let to = if to.is_empty() { &actor.email } else { to };
    mailer
        .send(to, TEST_SUBJECT, TEST_BODY)
        .await
        .map_err(|_| send_failed())?;
    Ok(private_response(
        Json(json!({ "sent": true, "to": to })).into_response(),
    ))
}

async fn settings(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let (revision, encrypted) = state.store.smtp_settings().await.map_err(unavailable)?;
    let settings = SmtpSettings::read(&state.config, &encrypted)
        .await
        .map_err(unavailable)?;
    Ok(view(revision, &settings))
}

fn view(revision: i64, s: &SmtpSettings) -> Response {
    private_response(
        Json(json!({
            "revision":revision, "enabled":s.enabled, "base":s.base,
            "host":s.smtp_host,"port":s.smtp_port,"from":s.smtp_from,
            "username":s.smtp_username,"has_password":!s.smtp_password.is_empty(),
            "tls":s.smtp_use_tls
        }))
        .into_response(),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Update {
    revision: i64,
    enabled: bool,
    base: url::Url,
    host: String,
    port: u16,
    from: String,
    username: String,
    password: Option<String>,
    tls: bool,
}

async fn save(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, method) = site_admin(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let context = login_context(&state, &request);
    let input: Update = read_json(request, BODY_LIMIT).await?;
    let (revision, encrypted) = state.store.smtp_settings().await.map_err(unavailable)?;
    let stale = || {
        api_error(
            StatusCode::CONFLICT,
            "SMTP settings changed. Reload before saving.",
        )
    };
    if input.revision != revision {
        return Err(stale());
    }
    let mut settings = SmtpSettings::read(&state.config, &encrypted)
        .await
        .map_err(unavailable)?;
    let host = input.host.trim();
    let username = input.username.trim();
    let changed = settings.smtp_host != host
        || settings.smtp_username != username
        || settings.smtp_port != i64::from(input.port)
        || settings.smtp_use_tls != input.tls;
    if username.is_empty() {
        settings.smtp_password.clear();
    } else if let Some(password) = input.password {
        settings.smtp_password = password;
    } else if changed {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "Re-enter SMTP credentials for the new relay",
        ));
    }
    settings.enabled = input.enabled;
    settings.base = input.base;
    settings.smtp_host = host.to_owned();
    settings.smtp_username = username.to_owned();
    settings.smtp_port = input.port.into();
    settings.smtp_from = input.from.trim().to_owned();
    settings.smtp_use_tls = input.tls;
    settings.validate().map_err(|_| {
        api_error(
            StatusCode::BAD_REQUEST,
            "Check SMTP host, port, sender, credentials and site URL",
        )
    })?;
    let key = ci_secret_crypto::load_key(&state.config.data_dir)
        .await
        .map_err(unavailable)?;
    let raw = zeroize::Zeroizing::new(
        serde_json::to_string(&settings).map_err(|e| unavailable(e.into()))?,
    );
    let encrypted = ci_secret_crypto::encrypt(&key, &raw).map_err(unavailable)?;
    let change = forged_store::SiteSettingsChange::Smtp {
        encrypted,
        revision,
        enabled: settings.enabled,
    };
    state
        .store
        .change_site_settings(actor.id, credential, change, context.as_context())
        .await
        .map_err(unavailable)?
        .ok_or_else(stale)?;
    Ok(view(revision + 1, &settings))
}
