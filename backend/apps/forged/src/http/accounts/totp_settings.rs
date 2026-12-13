use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::TotpSettingsError;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, utf8_percent_encode};
use serde::Deserialize;
use serde_json::json;

use super::{
    AccountState,
    browser_credentials::{signed_browser, signed_mutation},
    request::login_context,
    unauthorized, unavailable,
};
use crate::http::{api_error, private_response, read_json};

const MAX_REQUEST_BYTES: usize = 16 * 1024;
// Percent-encode the issuer and account label for a single URI path segment.
const LABEL_ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b':')
    .remove(b'=')
    .remove(b'@');

#[derive(Deserialize)]
struct CodeRequest {
    code: Option<String>,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/account/totp", get(status))
        .route("/api/account/totp/enroll", post(enroll))
        .route("/api/account/totp/verify", post(verify))
        .route("/api/account/totp/disable", post(disable))
        .route(
            "/api/account/totp/recovery-codes",
            get(recovery_status).post(regenerate_recovery),
        )
}

async fn status(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = signed_browser(&state, &headers).await?.1.identity;
    let enabled = state
        .store
        .account_totp_status(actor.id)
        .await
        .map_err(settings_error)?;
    Ok(private_response(
        Json(json!({ "enabled": enabled })).into_response(),
    ))
}

async fn enroll(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = signed_mutation(&state, &headers).await?.1.identity;
    let enrollment = state
        .store
        .enroll_account_totp(actor.id)
        .await
        .map_err(settings_error)?;
    let label = format!("forged:{}", enrollment.username);
    let label = utf8_percent_encode(&label, LABEL_ESCAPE);
    let url = format!(
        "otpauth://totp/{label}?algorithm=SHA1&digits=6&issuer=forged&period=30&secret={}",
        enrollment.secret,
    );
    Ok(private_response(
        Json(json!({ "secret": enrollment.secret, "otpauth_url": url })).into_response(),
    ))
}

async fn verify(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let actor = signed_mutation(&state, request.headers()).await?.1.identity;
    let context = login_context(&state, &request);
    let code = read_code(request).await?;
    let codes = state
        .store
        .verify_account_totp(actor.id, &code, context.as_context())
        .await
        .map_err(settings_error)?;
    Ok(private_response(
        Json(json!({ "recovery_codes": codes })).into_response(),
    ))
}

async fn disable(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let actor = signed_mutation(&state, request.headers()).await?.1.identity;
    let context = login_context(&state, &request);
    let code = read_code(request).await?;
    state
        .store
        .disable_account_totp(actor.id, &code, context.as_context())
        .await
        .map_err(settings_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn recovery_status(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = signed_browser(&state, &headers).await?.1.identity;
    let (unused, total) = state
        .store
        .account_totp_recovery_status(actor.id)
        .await
        .map_err(settings_error)?;
    Ok(private_response(
        Json(json!({ "unused": unused, "total": total })).into_response(),
    ))
}

async fn regenerate_recovery(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = signed_mutation(&state, &headers).await?.1.identity;
    let codes = state
        .store
        .replace_account_totp_recovery_codes(actor.id)
        .await
        .map_err(|error| match error {
            TotpSettingsError::Disabled => api_error(StatusCode::BAD_REQUEST, "enable 2FA first"),
            error => settings_error(error),
        })?;
    Ok(private_response(
        Json(json!({ "codes": codes })).into_response(),
    ))
}

async fn read_code(request: Request) -> Result<String, Response> {
    let input: Option<CodeRequest> = read_json(request, MAX_REQUEST_BYTES)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid json"))?;
    Ok(input.and_then(|input| input.code).unwrap_or_default())
}

fn settings_error(error: TotpSettingsError) -> Response {
    use TotpSettingsError::*;
    match error {
        InactiveAccount => unauthorized(),
        Maintenance => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        AlreadyEnabled => api_error(StatusCode::CONFLICT, "2FA already enabled"),
        NotEnrolled => api_error(
            StatusCode::BAD_REQUEST,
            "no enrollment in progress; call /enroll first",
        ),
        Disabled => api_error(StatusCode::BAD_REQUEST, "2FA not enabled"),
        InvalidCode => api_error(StatusCode::FORBIDDEN, "code did not match"),
        Changed => api_error(StatusCode::CONFLICT, "2FA settings changed"),
        Storage(error) => unavailable(error),
    }
}
