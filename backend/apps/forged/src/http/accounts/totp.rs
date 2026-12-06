use axum::{
    Json, Router,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use forged_store::{BrowserTotp, PasskeyTotpContext};
use serde::Deserialize;
use serde_json::json;

use super::super::{api_error, private_response, read_json};
use super::{AccountState, passkeys, request::authentication_attempt, session_response};

#[derive(Default, Deserialize)]
struct TotpRequest {
    totp_token: Option<String>,
    code: Option<String>,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new().route("/api/auth/login/totp", post(complete))
}

async fn complete(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let context = authentication_attempt(&state, &request)?;
    let headers = request.headers().clone();
    let passkey = passkeys::passkey_service(&state, &request);
    let browser = passkey.and_then(|passkeys| passkeys::browser_digest(passkeys, &headers));
    let passkey = passkey
        .zip(browser.as_deref())
        .map(|(service, browser)| PasskeyTotpContext {
            rp_id: service.rp_id(),
            browser,
        });
    let input = read_json::<Option<TotpRequest>>(request, 16 * 1024)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid json"))?
        .unwrap_or_default();
    let outcome = state
        .store
        .complete_password_totp(
            input.totp_token.as_deref().unwrap_or_default(),
            input.code.as_deref().unwrap_or_default(),
            context.as_context(),
            state
                .ldap
                .as_ref()
                .ok()
                .and_then(|directory| directory.as_deref())
                .map(crate::ldap::Directory::issuer),
            passkey,
        )
        .await
        .map_err(|error| {
            eprintln!("complete browser TOTP login: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "authentication unavailable",
            )
        })?;
    match outcome {
        BrowserTotp::Session(session) => session_response(&headers, &context, session),
        BrowserTotp::Retry(token) => Ok(private_response(
            (
                StatusCode::UNAUTHORIZED,
                Json(json!({ "error": "invalid code", "totp_token": token })),
            )
                .into_response(),
        )),
        BrowserTotp::Invalid => Err(api_error(
            StatusCode::UNAUTHORIZED,
            "invalid or expired 2FA token",
        )),
        BrowserTotp::Maintenance => Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        )),
    }
}
