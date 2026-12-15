use anyhow::Context;
use axum::{
    Json, Router,
    extract::{RawQuery, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use forged_store::{
    AccountCredential, AccountMutationRejected, BrowserPasswordHash, BrowserRecovery,
    BrowserSession,
};
use serde::Deserialize;
use serde_json::json;
use url::Url;
use zeroize::Zeroizing;

use crate::{
    http::{api_error, private_response, read_json, write_auth},
    mail::Mailer,
};

use super::{AccountState, auth_error, public_attempt, unauthorized, unavailable};

const RECOVERY_BODY_LIMIT: usize = 64 * 1024;

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/auth/forgot-password", post(forgot_password))
        .route("/api/auth/reset-password", post(reset_password))
        .route("/api/auth/verify-email", post(verify_email))
        .route(
            "/api/account/email/send-verification",
            post(send_verification),
        )
}

#[derive(Default, Deserialize)]
struct ForgotRequest {
    username: Option<String>,
    email: Option<String>,
}

async fn forgot_password(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let context = public_attempt(&state, &request).await?;
    let input: ForgotRequest = read_json::<Option<ForgotRequest>>(request, RECOVERY_BODY_LIMIT)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid json"))?
        .unwrap_or_default();
    if let Ok(Some(mailer)) = state.mailer.current(&state.store).await {
        let store = state.store;
        let base = mailer.base.clone();
        state.mail_tasks.try_spawn(async move {
            let mail = store
                .issue_browser_password_reset(
                    input.username.as_deref().unwrap_or_default(),
                    input.email.as_deref().unwrap_or_default(),
                    context.maintenance_admin,
                )
                .await;
            match mail {
                Ok(Some(mail)) => {
                    let link = recovery_link(base, "reset", &mail.token);
                    let body = format!(
                        "Someone requested a password reset for your forged account.\n\n\
                         Open this link within 30 minutes to choose a new password:\n\n{link}\n\n\
                         If you didn't request this, you can ignore this email.\n\n-- forged"
                    );
                    if mailer
                        .send(&mail.email, "[forged] Reset your password", &body)
                        .await
                        .is_err()
                    {
                        eprintln!("could not deliver password reset email");
                    }
                }
                Ok(None) => {}
                Err(_) => eprintln!("could not issue password reset"),
            }
        });
    }
    Ok(private_response(
        (StatusCode::ACCEPTED, Json(json!({"sent": true}))).into_response(),
    ))
}

async fn send_verification(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, credential) = write_auth::identify(&state.store, &headers)
        .await?
        .ok_or_else(unauthorized)?;
    write_auth::require_mutation(&state.store, &actor, credential, &headers).await?;
    let credential = credential.account(&headers).ok_or_else(unauthorized)?;
    let current = state
        .mailer
        .current(&state.store)
        .await
        .map_err(super::unavailable)?;

    let mail = state
        .store
        .issue_browser_email_verification(actor.id, &actor.email, credential)
        .await
        .map_err(
            |error| match error.downcast_ref::<AccountMutationRejected>() {
                Some(AccountMutationRejected::Inactive) => unauthorized(),
                Some(AccountMutationRejected::Maintenance) => api_error(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Forge is in maintenance mode",
                ),
                _ => {
                    eprintln!("could not issue email verification");
                    api_error(
                        StatusCode::INTERNAL_SERVER_ERROR,
                        "could not issue email verification",
                    )
                }
            },
        )?;
    let link = recovery_link(
        current.as_ref().map_or(state.mail_base, |m| m.base.clone()),
        "verify-email",
        &mail.token,
    );
    let body = if let Some(mailer) = current {
        deliver_verification(&mailer, &mail.email, &link)
            .await
            .map_err(|_| {
                eprintln!("could not deliver verification email");
                api_error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "could not send verification email",
                )
            })?;
        json!({"sent": true})
    } else {
        json!({"sent": false, "link": link.as_str()})
    };
    Ok(private_response(Json(body).into_response()))
}

pub(super) async fn queue_registration_verification(
    state: &AccountState,
    session: &BrowserSession,
) {
    let Ok(Some(mailer)) = state.mailer.current(&state.store).await else {
        return;
    };
    let store = state.store.clone();
    let base = mailer.base.clone();
    let id = session.identity.id;
    let email = session.identity.email.clone();
    let session_token = Zeroizing::new(session.token.clone());
    state.mail_tasks.try_spawn(async move {
        let credential = AccountCredential::BrowserSession(&session_token);
        match store
            .issue_browser_email_verification(id, &email, credential)
            .await
        {
            Ok(mail) => {
                let link = recovery_link(base, "verify-email", &mail.token);
                if deliver_verification(&mailer, &mail.email, &link)
                    .await
                    .is_err()
                {
                    eprintln!("could not deliver registration verification email");
                }
            }
            Err(_) => eprintln!("could not issue registration email verification"),
        }
    });
}

async fn deliver_verification(mailer: &Mailer, email: &str, link: &Url) -> anyhow::Result<()> {
    let body = format!(
        "Confirm your email address by opening the link below (valid for 24 hours):\n\n\
         {link}\n\n-- forged"
    );
    mailer
        .send(email, "[forged] Verify your email", &body)
        .await
}

fn recovery_link(mut base: Url, page: &str, token: &str) -> Url {
    base.path_segments_mut()
        .expect("mail base is a hierarchical HTTP URL")
        .pop_if_empty()
        .push(page);
    base.query_pairs_mut().append_pair("token", token);
    base
}

#[derive(Deserialize)]
struct ResetRequest {
    #[serde(default)]
    token: String,
    #[serde(default)]
    new_password: String,
}

async fn reset_password(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let context = public_attempt(&state, &request).await?;
    let input: ResetRequest = read_json(request, RECOVERY_BODY_LIMIT).await?;
    let password = Zeroizing::new(input.new_password);
    if password.len() < 8 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "password too short (min 8)",
        ));
    }
    let token = Zeroizing::new(input.token);
    if !valid_token(&token)
        || !state
            .store
            .password_reset_pending(&token)
            .await
            .map_err(unavailable)?
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid or expired token",
        ));
    }
    let slot = state.authentication.password_slot().map_err(auth_error)?;
    let password = tokio::task::spawn_blocking(move || {
        let _slot = slot;
        BrowserPasswordHash::new(&password)
    })
    .await
    .context("join password reset hashing")
    .and_then(|result| result)
    .map_err(unavailable)?;
    let result = state
        .store
        .redeem_browser_password_reset(&token, password, context.maintenance_admin)
        .await
        .map_err(unavailable)?;
    response(result)
}

#[derive(Deserialize)]
struct EmailRequest {
    #[serde(default)]
    token: String,
}

async fn verify_email(
    State(state): State<AccountState>,
    RawQuery(query): RawQuery,
    request: Request,
) -> Result<Response, Response> {
    let context = public_attempt(&state, &request).await?;
    let query_token = url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
        .find(|(name, _)| name == "token")
        .map(|(_, value)| value.into_owned());
    let token = Zeroizing::new(match query_token.filter(|token| !token.is_empty()) {
        Some(token) => token,
        None => {
            read_json::<EmailRequest>(request, RECOVERY_BODY_LIMIT)
                .await?
                .token
        }
    });
    if !valid_token(&token) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid or expired token",
        ));
    }
    let result = state
        .store
        .redeem_email_verification(&token, context.maintenance_admin)
        .await
        .map_err(unavailable)?;
    response(result)
}

fn response(outcome: BrowserRecovery) -> Result<Response, Response> {
    match outcome {
        BrowserRecovery::Completed => Ok(private_response(StatusCode::NO_CONTENT.into_response())),
        BrowserRecovery::Invalid => Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid or expired token",
        )),
        BrowserRecovery::Maintenance => Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        )),
    }
}

fn valid_token(token: &str) -> bool {
    token.len() == 48 && token.bytes().all(|byte| byte.is_ascii_hexdigit())
}
