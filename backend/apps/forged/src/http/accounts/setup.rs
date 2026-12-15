use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{BrowserPasswordHash, BrowserSetupError};
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use super::super::{api_error, read_json};
use super::{AccountState, auth_error, public_attempt, recovery, session_response, unavailable};

#[derive(Default, Deserialize)]
struct NewAccount {
    username: Option<String>,
    email: Option<String>,
    password: Option<String>,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/site-settings", get(site_settings))
        .route("/api/setup/init", post(initialize))
        .route("/api/auth/register", post(register))
}

async fn site_settings(State(state): State<AccountState>) -> Result<Response, Response> {
    let settings = state
        .store
        .public_site_settings()
        .await
        .map_err(unavailable)?;
    Ok(Json(settings).into_response())
}

async fn initialize(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let context = public_attempt(&state, &request).await?;
    if !state.store.needs_setup().await.map_err(unavailable)? {
        return Err(account_error(BrowserSetupError::SetupComplete));
    }
    let headers = request.headers().clone();
    let (username, email, password) = read_account(&state, request).await?;
    let config = state.config.clone();
    let session = state
        .store
        .initialize_browser_admin(
            &username,
            &email,
            password,
            context.as_context(),
            async move {
                tokio::task::spawn_blocking(move || config.provision_internal_token())
                    .await
                    .context("join internal key provisioning")?
            },
        )
        .await
        .map_err(account_error)?;
    session_response(&headers, &context, session)
}

async fn register(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let context = public_attempt(&state, &request).await?;
    let settings = state
        .store
        .public_site_settings()
        .await
        .map_err(unavailable)?;
    if !settings.allow_registration {
        return Err(account_error(BrowserSetupError::RegistrationDisabled));
    }
    let headers = request.headers().clone();
    let (username, email, password) = read_account(&state, request).await?;
    let session = state
        .store
        .register_browser_user(&username, &email, password, context.as_context())
        .await
        .map_err(account_error)?;
    recovery::queue_registration_verification(&state, &session).await;
    session_response(&headers, &context, session)
}

async fn read_account(
    state: &AccountState,
    request: Request,
) -> Result<(String, String, BrowserPasswordHash), Response> {
    let input = read_json::<Option<NewAccount>>(request, 16 * 1024)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid json"))?
        .unwrap_or_default();
    let username = input
        .username
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_owned();
    let email = input.email.as_deref().unwrap_or_default().trim().to_owned();
    let password = Zeroizing::new(input.password.unwrap_or_default());
    if username.is_empty() || email.is_empty() || password.len() < 8 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "username, email, and password (>=8 chars) required",
        ));
    }
    if username.contains('\0') || email.contains('\0') {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "username or email contains an invalid character",
        ));
    }
    let slot = state.authentication.password_slot().map_err(auth_error)?;
    let password = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        BrowserPasswordHash::new(&password)
    })
    .await
    .context("join account password hashing")
    .and_then(|result| result)
    .map_err(unavailable)?;
    Ok((username, email, password))
}

fn account_error(error: BrowserSetupError) -> Response {
    let (status, message) = match error {
        BrowserSetupError::ReadOnly => (
            StatusCode::NOT_IMPLEMENTED,
            "account writes are unavailable",
        ),
        BrowserSetupError::SetupComplete => (StatusCode::FORBIDDEN, "setup already complete"),
        BrowserSetupError::SetupRequired => (
            StatusCode::FORBIDDEN,
            "setup is required before registration",
        ),
        BrowserSetupError::RegistrationDisabled => (
            StatusCode::FORBIDDEN,
            "registration is disabled on this instance",
        ),
        BrowserSetupError::TwoFactorRequired => {
            (StatusCode::FORBIDDEN, "2FA is required by site-wide policy")
        }
        BrowserSetupError::AccountTaken => (
            StatusCode::BAD_REQUEST,
            "username or email is already in use",
        ),
        BrowserSetupError::Maintenance(message) => {
            return (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::CACHE_CONTROL, "private, no-store")],
                Json(json!({"error": message})),
            )
                .into_response();
        }
        BrowserSetupError::Unavailable(error) => return unavailable(error),
    };
    api_error(status, message)
}
