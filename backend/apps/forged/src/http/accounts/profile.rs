use std::time::Duration;

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::{patch, post},
};
use forged_store::{AccountMutationRejected, BrowserPasswordHash, Identity, VerifiedPassword};
use serde::Deserialize;
use serde_json::json;
use zeroize::Zeroizing;

use crate::http::{
    api_error, private_response, read_json,
    write_auth::{self, session_token},
};

use super::{AccountState, auth_error, authorize_write, request::login_context, session_cookie};

const BODY_LIMIT: usize = 64 * 1024;

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/account", patch(update_email))
        .route("/api/account/password", post(change_password))
        .route("/api/account/delete", post(close_account))
}

#[derive(Deserialize)]
struct EmailRequest {
    email: Option<String>,
}

#[derive(Default, Deserialize)]
struct PasswordRequest {
    current: Option<String>,
    new: Option<String>,
}

async fn update_email(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, method) = write_auth::identify(&state.store, &headers)
        .await?
        .ok_or_else(super::unauthorized)?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(super::unauthorized)?;
    let input: Option<EmailRequest> = read_json(request, BODY_LIMIT).await.map_err(invalid_json)?;
    let email = input
        .and_then(|body| body.email)
        .filter(|email| email.contains('@') && !email.contains(['\0', '\r', '\n']))
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "valid email required"))?;
    let updated = state
        .store
        .update_account_email(actor.id, &email, credential)
        .await
        .map_err(|error| mutation_error(error, "could not update account email"))?;
    Ok(private_response(
        Json(json!({
            "id": updated.id,
            "username": updated.username,
            "email": updated.email,
            "is_admin": updated.is_admin
        }))
        .into_response(),
    ))
}

async fn change_password(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let actor = authorize_write(&state, request.headers()).await?;
    let current_session = session_token(request.headers()).map(str::to_owned);
    let input = read_password_request(request).await?;
    let new_password = Zeroizing::new(input.new.unwrap_or_default());
    let checked =
        check_password(&state, &actor, input.current, "current password incorrect").await?;
    if new_password.len() < 8 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "new password must be at least 8 chars",
        ));
    }
    let slot = state.authentication.password_slot().map_err(auth_error)?;
    let hash = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        BrowserPasswordHash::new(&new_password)
    })
    .await
    .context("join account password hashing")
    .and_then(|result| result)
    .map_err(|error| mutation_error(error, "could not update account password"))?;
    state
        .store
        .change_account_password(actor.id, checked, hash, current_session.as_deref())
        .await
        .map_err(|error| {
            if matches!(
                error.downcast_ref::<AccountMutationRejected>(),
                Some(AccountMutationRejected::InvalidPassword)
            ) {
                api_error(StatusCode::FORBIDDEN, "current password incorrect")
            } else {
                mutation_error(error, "could not update account password")
            }
        })?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn close_account(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let actor = authorize_write(&state, request.headers()).await?;
    let context = login_context(&state, &request);
    let input = read_password_request(request).await?;
    let checked = check_password(&state, &actor, input.current, "password incorrect").await?;
    let cookie = session_cookie("", "Max-Age=0", context.secure)?;
    let repos = state.config.repos_dir();
    let id = actor.id;
    let _mirror_lock = tokio::task::spawn_blocking(move || {
        forged_git::lock_personal_mirrors(&repos, id, Duration::from_secs(5))
    })
    .await
    .context("join personal mirror lock")
    .and_then(|result| result)
    .map_err(|error| {
        eprintln!("could not acquire personal mirror lock: {error:#}");
        api_error(
            StatusCode::CONFLICT,
            "personal repository mirrors are busy; retry shortly",
        )
    })?;
    state
        .store
        .retire_own_account(actor.id, checked)
        .await
        .map_err(|error| mutation_error(error, "could not close account"))?;
    let info = context.as_context();
    if let Err(error) = state
        .store
        .record_account_audit(&actor, "user.delete", info.ip, info.user_agent, "")
        .await
    {
        eprintln!("could not record account closure: {error:#}");
    }
    let mut response = private_response(StatusCode::NO_CONTENT.into_response());
    response.headers_mut().append(header::SET_COOKIE, cookie);
    Ok(response)
}

async fn read_password_request(request: Request) -> Result<PasswordRequest, Response> {
    Ok(read_json::<Option<PasswordRequest>>(request, BODY_LIMIT)
        .await
        .map_err(invalid_json)?
        .unwrap_or_default())
}

async fn check_password(
    state: &AccountState,
    actor: &Identity,
    current: Option<String>,
    message: &'static str,
) -> Result<VerifiedPassword, Response> {
    let (checked, _) = state
        .authentication
        .verify_browser_password(&actor.username, Zeroizing::new(current.unwrap_or_default()))
        .await
        .map_err(auth_error)?;
    checked.ok_or_else(|| api_error(StatusCode::FORBIDDEN, message))
}

fn invalid_json(_: Response) -> Response {
    api_error(StatusCode::BAD_REQUEST, "invalid json")
}

fn mutation_error(error: anyhow::Error, failure: &'static str) -> Response {
    let (status, message) = match error.downcast_ref::<AccountMutationRejected>() {
        Some(AccountMutationRejected::Inactive) => (StatusCode::UNAUTHORIZED, "unauthorized"),
        Some(AccountMutationRejected::InvalidPassword) => {
            (StatusCode::FORBIDDEN, "password incorrect")
        }
        Some(AccountMutationRejected::LastAdministrator) => (
            StatusCode::CONFLICT,
            "cannot remove the last active site administrator",
        ),
        Some(AccountMutationRejected::Maintenance) => (
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        None => {
            eprintln!("{failure}: {error:#}");
            (StatusCode::INTERNAL_SERVER_ERROR, failure)
        }
    };
    api_error(status, message)
}
