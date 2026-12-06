use std::{future::Future, time::Duration};

use anyhow::Context;
use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use forged_store::{
    AccountCredential, AdminAccountChange, AdminAccountError, AdminNewAccount, BrowserPasswordHash,
    Identity,
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use super::{
    AccountState,
    admin_directory::read_error,
    admin_only, api_error, auth_error, private_response,
    request::{RequestLoginContext, login_context},
    site_admin, unauthorized, unavailable, write_auth,
};
use crate::http::read_json;

const BODY_LIMIT: usize = 16 * 1024;

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/users", post(create))
        .route("/api/admin/users/{username}", delete(retire))
        .route(
            "/api/admin/users/{username}/reset-password",
            post(reset_password),
        )
        .route("/api/admin/users/{username}/admin", post(set_admin))
        .route(
            "/api/admin/users/{username}/disable-totp",
            post(disable_totp),
        )
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct NewUser {
    username: String,
    email: String,
    password: Option<String>,
    admin: bool,
}

#[derive(Serialize)]
struct CreatedUser<'a> {
    id: i64,
    username: &'a str,
    email: &'a str,
    is_admin: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    generated_password: Option<&'a str>,
}

async fn create(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let admin = AdminRequest::authenticate(&state, &request).await?;
    let input: NewUser = read_json(request, BODY_LIMIT).await?;
    let username = input.username.trim();
    let email = input.email.trim();
    if username.is_empty() || email.is_empty() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "username and email required",
        ));
    }
    if username.contains('\0') || email.contains('\0') {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid username or email",
        ));
    }
    let prepared = prepare_password(&state, input.password).await?;
    let id = state
        .store
        .admin_create_account(
            admin.actor.id,
            admin.credential()?,
            AdminNewAccount {
                username,
                email,
                password: prepared.hash,
                is_admin: input.admin,
            },
            admin.context.as_context(),
        )
        .await
        .map_err(account_error)?;
    let response = CreatedUser {
        id,
        username,
        email,
        is_admin: input.admin,
        generated_password: prepared
            .generated
            .as_ref()
            .map(|password| password.as_str()),
    };
    Ok(private_response(
        (StatusCode::CREATED, Json(response)).into_response(),
    ))
}

#[derive(Serialize)]
struct ResetPasswordResponse<'a> {
    username: &'a str,
    generated_password: &'a str,
}

async fn reset_password(
    State(state): State<AccountState>,
    Path(username): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let admin = AdminRequest::authenticate(&state, &request).await?;
    let password = generate_password()?;
    let hash = hash_password(&state, password.clone()).await?;
    admin
        .change(&state, &username, AdminAccountChange::ResetPassword(hash))
        .await?;
    Ok(private_response(
        Json(ResetPasswordResponse {
            username: &username,
            generated_password: password.as_str(),
        })
        .into_response(),
    ))
}

#[derive(Deserialize)]
struct AdminRole {
    #[serde(default)]
    admin: bool,
}

async fn set_admin(
    State(state): State<AccountState>,
    Path(username): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let admin = AdminRequest::authenticate(&state, &request).await?;
    let role: AdminRole = read_json(request, BODY_LIMIT).await?;
    admin
        .change(&state, &username, AdminAccountChange::SetAdmin(role.admin))
        .await?;
    Ok(private_response(
        Json(serde_json::json!({"username": username, "is_admin": role.admin})).into_response(),
    ))
}

async fn disable_totp(
    State(state): State<AccountState>,
    Path(username): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let admin = AdminRequest::authenticate(&state, &request).await?;
    admin
        .change(&state, &username, AdminAccountChange::DisableTotp)
        .await?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn retire(
    State(state): State<AccountState>,
    Path(username): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let admin = AdminRequest::authenticate(&state, &request).await?;
    let id = state
        .store
        .admin_account_target_id(admin.actor.id, admin.credential()?, &username)
        .await
        .map_err(read_error)?
        .ok_or_else(|| account_error(AdminAccountError::Missing))?;
    let repos = state.config.repos_dir();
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
    admin
        .change(
            &state,
            &username,
            AdminAccountChange::Retire { locked_id: id },
        )
        .await?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

struct AdminRequest {
    actor: Identity,
    method: write_auth::Credential,
    headers: HeaderMap,
    context: RequestLoginContext,
}

impl AdminRequest {
    fn authenticate<'a>(
        state: &'a AccountState,
        request: &Request,
    ) -> impl Future<Output = Result<Self, Response>> + Send + use<'a> {
        let headers = request.headers().clone();
        let context = login_context(state, request);
        async move {
            let (actor, method) = site_admin(state, &headers).await?;
            write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
            Ok(Self {
                actor,
                method,
                headers,
                context,
            })
        }
    }

    fn credential(&self) -> Result<AccountCredential<'_>, Response> {
        self.method.account(&self.headers).ok_or_else(unauthorized)
    }

    async fn change(
        &self,
        state: &AccountState,
        username: &str,
        change: AdminAccountChange,
    ) -> Result<(), Response> {
        state
            .store
            .admin_change_account(
                self.actor.id,
                self.credential()?,
                username,
                change,
                self.context.as_context(),
            )
            .await
            .map_err(account_error)
    }
}

struct PreparedPassword {
    hash: BrowserPasswordHash,
    generated: Option<Zeroizing<String>>,
}

async fn prepare_password(
    state: &AccountState,
    supplied: Option<String>,
) -> Result<PreparedPassword, Response> {
    let password = Zeroizing::new(supplied.unwrap_or_default());
    if password.is_empty() {
        let generated = generate_password()?;
        let hash = hash_password(state, generated.clone()).await?;
        return Ok(PreparedPassword {
            hash,
            generated: Some(generated),
        });
    }
    if password.len() < 8 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "password too short (min 8)",
        ));
    }
    let hash = hash_password(state, password).await?;
    Ok(PreparedPassword {
        hash,
        generated: None,
    })
}

fn generate_password() -> Result<Zeroizing<String>, Response> {
    let mut bytes = Zeroizing::new([0u8; 16]);
    getrandom::fill(bytes.as_mut())
        .map_err(|error| unavailable(anyhow::anyhow!("generate account password: {error}")))?;
    Ok(Zeroizing::new(URL_SAFE_NO_PAD.encode(&*bytes)))
}

async fn hash_password(
    state: &AccountState,
    password: Zeroizing<String>,
) -> Result<BrowserPasswordHash, Response> {
    let slot = state.authentication.password_slot().map_err(auth_error)?;
    tokio::task::spawn_blocking(move || {
        let _slot = slot;
        BrowserPasswordHash::new(&password)
    })
    .await
    .context("join account password hashing")
    .and_then(|result| result)
    .map_err(unavailable)
}

fn account_error(error: AdminAccountError) -> Response {
    match error {
        AdminAccountError::Forbidden => admin_only(),
        AdminAccountError::Missing => api_error(StatusCode::NOT_FOUND, "user not found"),
        AdminAccountError::Inactive => api_error(StatusCode::BAD_REQUEST, "user is disabled"),
        AdminAccountError::Taken => api_error(
            StatusCode::BAD_REQUEST,
            "username or email is already in use",
        ),
        AdminAccountError::Invalid => {
            api_error(StatusCode::BAD_REQUEST, "invalid username or email")
        }
        AdminAccountError::LastAdministrator => api_error(
            StatusCode::CONFLICT,
            "cannot remove the last active site administrator",
        ),
        AdminAccountError::TargetChanged => {
            api_error(StatusCode::CONFLICT, "account changed; retry shortly")
        }
        AdminAccountError::Database(error) => unavailable(error),
    }
}
