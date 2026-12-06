use axum::{
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use forged_store::{BrowserCredentialError, BrowserCredentialProof, CredentialBrowser};
use serde::Deserialize;
use zeroize::Zeroizing;

use super::{AccountState, auth_error, unavailable};
use crate::http::{api_error, write_auth};

#[derive(Default, Deserialize)]
pub(super) struct Credentials {
    #[serde(default)]
    pub(super) password: String,
    #[serde(default)]
    totp_code: String,
}

pub(super) async fn signed_browser<'a>(
    state: &AccountState,
    headers: &'a HeaderMap,
) -> Result<(&'a str, CredentialBrowser), Response> {
    let denied = || {
        api_error(
            StatusCode::FORBIDDEN,
            "a signed-in browser session is required",
        )
    };
    if headers.contains_key(header::AUTHORIZATION) {
        return Err(denied());
    }
    let session = write_auth::session_token(headers).ok_or_else(denied)?;
    let browser = state
        .store
        .credential_browser(session)
        .await
        .map_err(unavailable)?
        .ok_or_else(denied)?;
    Ok((session, browser))
}

pub(super) async fn signed_mutation<'a>(
    state: &AccountState,
    headers: &'a HeaderMap,
) -> Result<(&'a str, CredentialBrowser), Response> {
    let (session, browser) = signed_browser(state, headers).await?;
    write_auth::require_mutation(
        &state.store,
        &browser.identity,
        write_auth::Credential::Session,
        headers,
    )
    .await?;
    Ok((session, browser))
}

pub(super) async fn verify_credentials(
    state: &AccountState,
    browser: &CredentialBrowser,
    input: Credentials,
) -> Result<BrowserCredentialProof, Response> {
    let password = Zeroizing::new(input.password);
    let checked = if password.is_empty() {
        None
    } else {
        let (proof, _) = state
            .authentication
            .verify_browser_password(&browser.identity.username, password)
            .await
            .map_err(auth_error)?;
        Some(proof.ok_or_else(|| api_error(StatusCode::FORBIDDEN, "incorrect current password"))?)
    };
    browser
        .credential_proof(checked, &input.totp_code)
        .map_err(|error| match error {
            BrowserCredentialError::PasswordRequired => api_error(
                StatusCode::FORBIDDEN,
                "verify your current password or sign in again",
            ),
            BrowserCredentialError::PasswordChanged => api_error(
                StatusCode::CONFLICT,
                "sign in and verify your current credentials again",
            ),
            BrowserCredentialError::InvalidTotp => {
                api_error(StatusCode::FORBIDDEN, "incorrect authenticator code")
            }
        })
}
