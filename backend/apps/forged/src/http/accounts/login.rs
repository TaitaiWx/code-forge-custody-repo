use axum::{
    Json, Router,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use forged_store::{LdapIdentityClaim, LoginContext, PasswordLogin};
use serde::Deserialize;
use zeroize::Zeroizing;

use crate::{
    http::{api_error, authentication::AuthError, private_response, read_json, write_auth},
    ldap::DirectoryError,
};

use super::{
    AccountState, auth_error,
    request::{authentication_attempt, login_context},
    session_cookie, session_response, unavailable,
};

const LOGIN_BODY_LIMIT: usize = 64 * 1024;

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/auth/login", post(login))
        .route("/api/auth/logout", post(logout))
}

#[derive(Deserialize)]
struct LoginRequest {
    #[serde(default)]
    username: String,
    #[serde(default)]
    password: String,
}

async fn login(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let context = authentication_attempt(&state, &request)?;
    let headers = request.headers().clone();
    let input: LoginRequest = read_json(request, LOGIN_BODY_LIMIT).await?;
    let password = Zeroizing::new(input.password);
    if input.username.is_empty() || input.username.contains('\0') {
        return Err(invalid_credentials(&state).await?);
    }
    let (verified, password) = state
        .authentication
        .verify_browser_password(&input.username, password)
        .await
        .map_err(auth_error)?;
    let outcome = match verified {
        Some(verified) => state
            .store
            .begin_password_login(verified, context.as_context())
            .await
            .map_err(unavailable)?,
        None => ldap_login(&state, &input.username, &password, context.as_context()).await?,
    };
    match outcome {
        PasswordLogin::Session(session) => session_response(&headers, &context, session),
        PasswordLogin::Totp(token) => {
            let response = private_response(Json(serde_json::json!({
                "totp_required": true, "totp_token": token
            })).into_response());
            write_auth::seed_browser_cookie(&headers, context.secure, response)
        }
        PasswordLogin::Invalid => {
            if let Err(error) = state.store.record_failed_password_login(&input.username, context.as_context()).await {
                eprintln!("could not record failed password login: {error:#}");
            }
            Err(invalid_credentials(&state).await?)
        }
        PasswordLogin::Maintenance => Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE, "Forge is in maintenance mode",
        )),
        PasswordLogin::FactorRequired(reason) => Err(private_response((
            StatusCode::FORBIDDEN,
            Json(serde_json::json!({
                "error": format!("2FA is required by your organization. Enable it on /account before signing in. ({reason})")
            })),
        ).into_response())),
    }
}

async fn invalid_credentials(state: &AccountState) -> Result<Response, Response> {
    if state
        .store
        .storage_maintenance_message()
        .await
        .map_err(unavailable)?
        .is_some()
    {
        return Ok(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ));
    }
    Ok(api_error(StatusCode::UNAUTHORIZED, "invalid credentials"))
}

async fn ldap_login(
    state: &AccountState,
    username: &str,
    password: &str,
    context: LoginContext<'_>,
) -> Result<PasswordLogin, Response> {
    if password.is_empty() {
        return Ok(PasswordLogin::Invalid);
    }
    let unavailable_directory = || {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "directory authentication unavailable",
        )
    };
    let Some(directory) = state.ldap.as_ref().map_err(|_| unavailable_directory())? else {
        return Ok(PasswordLogin::Invalid);
    };
    let Some(user) =
        directory
            .authenticate(username, password)
            .await
            .map_err(|error| match error {
                DirectoryError::Busy => auth_error(AuthError::Busy),
                DirectoryError::Unavailable => unavailable_directory(),
            })?
    else {
        return Ok(PasswordLogin::Invalid);
    };
    let email = user.email.trim();
    let usable_email = email.len() <= 254 && email.parse::<lettre::Address>().is_ok();
    state
        .store
        .begin_ldap_login(
            LdapIdentityClaim {
                issuer: directory.issuer(),
                dn: &user.dn,
                username: &user.username,
                new_account_email: usable_email.then_some(email),
            },
            context,
        )
        .await
        .map_err(unavailable)
}

async fn logout(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let context = login_context(&state, &request);
    let token = write_auth::session_token(request.headers()).map(str::to_owned);
    if let Some(token) = token {
        write_auth::verify_csrf(request.headers())?;
        state
            .store
            .delete_browser_session(&token)
            .await
            .map_err(unavailable)?;
    }
    let mut response = private_response(StatusCode::NO_CONTENT.into_response());
    let cookie = session_cookie("", "Max-Age=0", context.secure)?;
    response.headers_mut().append(header::SET_COOKIE, cookie);
    Ok(response)
}
