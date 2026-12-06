use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use forged_store::{
    BrowserCredentialProof, PasskeyError, PasskeyLogin, PasskeyRegistration, VerifiedPasskeyUse,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use webauthn_rs_core::proto::{PublicKeyCredential, RegisterPublicKeyCredential};

use crate::{
    http::{api_error, private_response, read_json, write_auth},
    passkey::{Authentication, Passkeys, Registration},
};

use super::{
    AccountState, admin_only,
    browser_credentials::{Credentials, signed_browser, signed_mutation, verify_credentials},
    request::{limit_authentication, login_context},
    session_response, site_admin, unauthorized, unavailable,
};

const BODY_LIMIT: usize = 64 * 1024;

#[derive(Deserialize)]
struct BeginRegistration {
    #[serde(flatten)]
    credentials: Credentials,
    name: String,
}

#[derive(Deserialize)]
struct Finish<T> {
    challenge_id: String,
    credential: T,
}

#[derive(Deserialize, Serialize)]
struct RegistrationChallenge {
    registration: Registration,
    proof: BrowserCredentialProof,
    name: String,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/auth/passkeys", get(available))
        .route("/api/auth/passkeys/login/begin", post(begin_login))
        .route("/api/auth/passkeys/login/finish", post(finish_login))
        .route("/api/account/passkeys", get(list))
        .route(
            "/api/account/passkeys/register/begin",
            post(begin_registration),
        )
        .route(
            "/api/account/passkeys/register/finish",
            post(finish_registration),
        )
        .route("/api/account/passkeys/{id}", delete(remove))
        .route("/api/admin/users/{username}/passkeys", delete(admin_revoke))
        .layer(axum::middleware::map_response(no_store))
}

async fn available(State(state): State<AccountState>, request: Request) -> impl IntoResponse {
    Json(json!({ "available": passkey_service(&state, &request).is_some() }))
}

async fn list(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let (_, browser) = signed_browser(&state, request.headers()).await?;
    let passkeys = state
        .store
        .list_passkeys(browser.identity.id)
        .await
        .map_err(unavailable)?;
    Ok(Json(
        json!({ "available": passkey_service(&state, &request).is_some(), "passkeys": passkeys,
        "totp_enabled": browser.totp_enabled }),
    )
    .into_response())
}

async fn begin_registration(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let passkeys = check_origin(&state, &request)?;
    limit_authentication(&state, &request)?;
    let headers = request.headers().clone();
    let (session, browser) = signed_mutation(&state, &headers).await?;
    let input: BeginRegistration = read_json(request, BODY_LIMIT).await?;
    let name = input.name.trim();
    if name.is_empty() || name.chars().count() > 64 || name.chars().any(char::is_control) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "use a passkey name between 1 and 64 characters",
        ));
    }
    require_password(&input.credentials)?;
    let proof = verify_credentials(&state, &browser, input.credentials).await?;
    let handle = state
        .store
        .prepare_passkey_registration(session, &proof)
        .await
        .map_err(passkey_error)?;
    let keys = state
        .store
        .list_passkeys(browser.identity.id)
        .await
        .map_err(unavailable)?;
    let (options, registration) = passkeys
        .begin_registration(&handle, &browser.identity.username, &keys)
        .map_err(unavailable)?;
    let payload = serde_json::to_string(&RegistrationChallenge {
        registration,
        proof: proof.clone(),
        name: name.to_owned(),
    })
    .map_err(|error| unavailable(error.into()))?;
    let token = challenge_token()?;
    state
        .store
        .save_passkey_registration(session, &proof, passkeys.origin(), &token, &payload)
        .await
        .map_err(passkey_error)?;
    Ok(Json(json!({ "challenge_id": token, "public_key": options.public_key })).into_response())
}

async fn finish_registration(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let passkeys = check_origin(&state, &request)?;
    let context = limit_authentication(&state, &request)?;
    let headers = request.headers().clone();
    let (session, browser) = signed_mutation(&state, &headers).await?;
    let input: Finish<RegisterPublicKeyCredential> = read_json(request, BODY_LIMIT).await?;
    let payload = state
        .store
        .consume_passkey_registration(
            browser.identity.id,
            session,
            passkeys.origin(),
            &input.challenge_id,
        )
        .await
        .map_err(unavailable)?
        .ok_or_else(invalid_proof)?;
    let saved: RegistrationChallenge =
        serde_json::from_str(&payload).map_err(|_| invalid_proof())?;
    let verified = passkeys
        .register(&saved.registration, &input.credential)
        .map_err(|_| invalid_proof())?;
    let key = state
        .store
        .create_passkey(
            session,
            &saved.proof,
            PasskeyRegistration {
                rp_id: passkeys.rp_id(),
                name: &saved.name,
                credential_id: &verified.id,
                credential: &verified.payload,
            },
            context.as_context(),
        )
        .await
        .map_err(passkey_error)?;
    Ok((StatusCode::CREATED, Json(key)).into_response())
}

async fn begin_login(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let passkeys = check_origin(&state, &request)?;
    limit_authentication(&state, &request)?;
    let browser = login_browser(passkeys, request.headers())?;
    let (options, authentication) = passkeys.begin_authentication().map_err(unavailable)?;
    let payload =
        serde_json::to_string(&authentication).map_err(|error| unavailable(error.into()))?;
    let token = challenge_token()?;
    state
        .store
        .save_passkey_login(&browser, &token, &payload)
        .await
        .map_err(unavailable)?;
    Ok(Json(json!({ "challenge_id": token, "public_key": options.public_key })).into_response())
}

async fn finish_login(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let passkeys = check_origin(&state, &request)?;
    let context = limit_authentication(&state, &request)?;
    let headers = request.headers().clone();
    let browser = login_browser(passkeys, &headers)?;
    let input: Finish<PublicKeyCredential> = read_json(request, BODY_LIMIT).await?;
    let payload = state
        .store
        .consume_passkey_login(&browser, &input.challenge_id)
        .await
        .map_err(unavailable)?
        .ok_or_else(invalid_proof)?;
    let auth: Authentication = serde_json::from_str(&payload).map_err(|_| invalid_proof())?;
    let handle = input
        .credential
        .get_user_unique_id()
        .filter(|id| id.len() == 32)
        .ok_or_else(invalid_proof)?;
    let handle = URL_SAFE_NO_PAD.encode(handle);
    let credential_id = input.credential.get_credential_id();
    if credential_id.is_empty() || credential_id.len() > 1023 {
        return Err(invalid_proof());
    }
    let credential_id = URL_SAFE_NO_PAD.encode(credential_id);
    let stored = state
        .store
        .passkey_for_assertion(passkeys.rp_id(), &credential_id, &handle)
        .await
        .map_err(unavailable)?
        .ok_or_else(invalid_proof)?;
    let updated = passkeys
        .authenticate(auth, &input.credential, &stored)
        .map_err(|_| invalid_proof())?;
    let result = state
        .store
        .finish_passkey_login(
            VerifiedPasskeyUse {
                original: &stored,
                updated_credential: &updated,
                handle: &handle,
                browser: &browser,
            },
            context.as_context(),
        )
        .await
        .map_err(passkey_error)?;
    match result {
        PasskeyLogin::Session(session) => session_response(&headers, &context, session),
        PasskeyLogin::Totp(token) => {
            Ok(Json(json!({ "totp_required": true, "totp_token": token })).into_response())
        }
        PasskeyLogin::SsoRequired => Err(api_error(
            StatusCode::FORBIDDEN,
            "this organization requires its single sign-on provider",
        )),
        PasskeyLogin::FactorRequired(reason) => Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": format!("an authenticator code is required by {reason}") })),
        )
            .into_response()),
    }
}

async fn remove(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let id = id.parse().ok().filter(|id| *id > 0).ok_or_else(not_found)?;
    let context = limit_authentication(&state, &request)?;
    let headers = request.headers().clone();
    let (session, browser) = signed_mutation(&state, &headers).await?;
    let credentials: Credentials = read_json(request, BODY_LIMIT).await?;
    require_password(&credentials)?;
    let proof = verify_credentials(&state, &browser, credentials).await?;
    state
        .store
        .delete_passkey(session, &proof, id, context.as_context())
        .await
        .map_err(passkey_error)?;
    Ok(StatusCode::NO_CONTENT.into_response())
}

async fn admin_revoke(
    State(state): State<AccountState>,
    Path(username): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let (actor, method) = site_admin(&state, request.headers()).await?;
    write_auth::require_mutation(&state.store, &actor, method, request.headers()).await?;
    let credential = method.account(request.headers()).ok_or_else(unauthorized)?;
    let context = login_context(&state, &request);
    match state
        .store
        .admin_revoke_passkeys(actor.id, credential, &username, context.as_context())
        .await
    {
        Ok(()) => Ok(StatusCode::NO_CONTENT.into_response()),
        Err(PasskeyError::NotFound) => Err(api_error(StatusCode::NOT_FOUND, "user not found")),
        Err(error) => Err(passkey_error(error)),
    }
}

pub(super) fn passkey_service<'a>(
    state: &'a AccountState,
    request: &Request,
) -> Option<&'a Passkeys> {
    state.passkeys.as_deref().filter(|passkeys| {
        passkeys.origin().starts_with("http://") || state.transport.secure(request)
    })
}

fn check_origin<'a>(state: &'a AccountState, request: &Request) -> Result<&'a Passkeys, Response> {
    let passkeys = passkey_service(state, request).ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "passkeys require the configured Forge browser URL",
        )
    })?;
    if !browser_origin_matches(passkeys, request.headers()) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "open Forge using its configured browser URL",
        ));
    }
    Ok(passkeys)
}

pub(super) fn browser_origin_matches(passkeys: &Passkeys, headers: &HeaderMap) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let origin_matches = origins
        .next()
        .is_none_or(|origin| origin.as_bytes() == passkeys.origin().as_bytes());
    origin_matches
        && origins.next().is_none()
        && headers
            .get("sec-fetch-site")
            .is_none_or(|site| matches!(site.as_bytes(), b"same-origin" | b"none"))
}

pub(super) fn browser_digest(passkeys: &Passkeys, headers: &HeaderMap) -> Option<String> {
    if headers.contains_key(header::AUTHORIZATION) || !browser_origin_matches(passkeys, headers) {
        return None;
    }
    write_auth::cookie(headers, write_auth::CSRF_COOKIE)
        .map(|cookie| passkeys.browser_digest(cookie))
}

fn login_browser(passkeys: &Passkeys, headers: &HeaderMap) -> Result<String, Response> {
    write_auth::verify_csrf(headers)?;
    browser_digest(passkeys, headers)
        .ok_or_else(|| api_error(StatusCode::FORBIDDEN, "a browser session is required"))
}

fn require_password(credentials: &Credentials) -> Result<(), Response> {
    if credentials.password.is_empty() {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "verify your current password",
        ));
    }
    Ok(())
}

fn challenge_token() -> Result<String, Response> {
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not issue passkey challenge",
        )
    })?;
    Ok(URL_SAFE_NO_PAD.encode(random))
}

async fn no_store(response: Response) -> Response {
    private_response(response)
}

fn invalid_proof() -> Response {
    api_error(
        StatusCode::UNAUTHORIZED,
        "invalid or expired passkey verification",
    )
}

fn not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "passkey not found")
}

fn passkey_error(error: PasskeyError) -> Response {
    match error {
        PasskeyError::InvalidProof => invalid_proof(),
        PasskeyError::NotFound => not_found(),
        PasskeyError::AdminRequired => admin_only(),
        PasskeyError::Maintenance => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        PasskeyError::CredentialsChanged => api_error(
            StatusCode::CONFLICT,
            "sign in and verify your current credentials again",
        ),
        PasskeyError::Limit => api_error(
            StatusCode::CONFLICT,
            "an account can have at most 10 passkeys",
        ),
        PasskeyError::AlreadyRegistered => {
            api_error(StatusCode::CONFLICT, "this passkey is already registered")
        }
        PasskeyError::Unavailable(error) => unavailable(error),
    }
}
