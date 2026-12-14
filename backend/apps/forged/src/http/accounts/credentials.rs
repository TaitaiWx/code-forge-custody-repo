use std::net::SocketAddr;

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, RawQuery, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use forged_store::{Identity, PERSONAL_ACCESS_TOKEN_PREFIX, TokenScopes};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    AccountState,
    browser_credentials::{signed_browser, signed_mutation},
};
use crate::http::{api_error, private_response, read_json, write_auth::session_token};

const MAX_REQUEST_BYTES: usize = 64 * 1024;

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/account/sessions", get(list_sessions))
        .route("/api/account/sessions/{prefix}", delete(revoke_session))
        .route(
            "/api/account/sessions/revoke-others",
            post(revoke_other_sessions),
        )
        .route("/api/account/login-history", get(list_login_history))
        .route("/api/user/tokens", get(list_tokens).post(create_token))
        .route("/api/user/tokens/{id}", delete(delete_token))
}

async fn list_sessions(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = signed_browser(&state, &headers).await?.1.identity;
    let sessions = state
        .store
        .list_account_sessions(actor.id, session_token(&headers))
        .await
        .map_err(store_error)?;
    Ok(private_response(Json(sessions).into_response()))
}

async fn revoke_session(
    State(state): State<AccountState>,
    Path(prefix): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let actor = signed_mutation(&state, request.headers()).await?.1.identity;
    if prefix.len() < 4 {
        return Err(api_error(StatusCode::BAD_REQUEST, "session id too short"));
    }
    let not_found = || api_error(StatusCode::NOT_FOUND, "no session matches that id");
    if !prefix.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(not_found());
    }
    let display_id = state
        .store
        .revoke_account_session(actor.id, &prefix)
        .await
        .map_err(store_error)?
        .ok_or_else(not_found)?;
    audit_session_change(
        &state,
        &actor,
        request,
        "session.revoke",
        json!({ "prefix": &prefix[..prefix.len().min(display_id.len())] }),
    )
    .await;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn revoke_other_sessions(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let actor = signed_mutation(&state, request.headers()).await?.1.identity;
    let count = state
        .store
        .revoke_other_account_sessions(actor.id, session_token(request.headers()))
        .await
        .map_err(store_error)?;
    audit_session_change(
        &state,
        &actor,
        request,
        "session.revoke_all_others",
        json!({ "count": count }),
    )
    .await;
    Ok(private_response(
        Json(json!({ "revoked": count })).into_response(),
    ))
}

async fn list_login_history(
    State(state): State<AccountState>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = signed_browser(&state, &headers).await?.1.identity;
    let limit = url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
        .find(|(key, _)| key == "limit")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or(50);
    let history = state
        .store
        .list_account_login_history(actor.id, limit)
        .await
        .map_err(store_error)?;
    Ok(private_response(Json(history).into_response()))
}

async fn list_tokens(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = signed_browser(&state, &headers).await?.1.identity;
    let tokens = state
        .store
        .list_personal_access_tokens(actor.id)
        .await
        .map_err(store_error)?;
    Ok(private_response(Json(tokens).into_response()))
}

#[derive(Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct NewToken {
    expires_in_days: Option<u16>,
    name: Option<String>,
    #[serde(default)]
    scopes: Value,
}

async fn create_token(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (session, browser) = signed_mutation(&state, &headers).await?;
    let input: Option<NewToken> = read_json(request, MAX_REQUEST_BYTES)
        .await
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid json"))?;
    let input = input.unwrap_or_default();
    let name = input
        .name
        .filter(|name| !name.is_empty())
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "name required"))?;
    let invalid = || {
        api_error(
            StatusCode::BAD_REQUEST,
            "expected git:read:<repository id> or repo with optional account:ssh or admin",
        )
    };
    let scopes = match input.scopes {
        Value::Null => "repo".to_owned(),
        Value::String(scopes) => scopes,
        list => serde_json::from_value::<Vec<String>>(list)
            .map_err(|_| invalid())?
            .join(","),
    };
    let scopes = TokenScopes::parse(&scopes).ok_or_else(invalid)?;
    let expires_at = match input.expires_in_days {
        Some(days @ 1..=365) => Some(jiff::Timestamp::now().as_second() + i64::from(days) * 86400),
        Some(_) => {
            return Err(api_error(
                StatusCode::BAD_REQUEST,
                "expires_in_days must be 1 to 365",
            ));
        }
        None => None,
    };
    if let Some(repo) = scopes.read_repo
        && !state
            .store
            .can_read_repository_id(repo, browser.identity.id)
            .await
            .map_err(store_error)?
    {
        return Err(api_error(StatusCode::FORBIDDEN, "repository unavailable"));
    }
    if scopes.admin && !browser.identity.is_admin {
        return Err(super::admin_only());
    }
    let failed = || api_error(StatusCode::BAD_REQUEST, "could not create token");
    let mut entropy = [0; 24];
    getrandom::fill(&mut entropy).map_err(|_| failed())?;
    let plaintext = format!(
        "{PERSONAL_ACCESS_TOKEN_PREFIX}{}",
        URL_SAFE_NO_PAD.encode(entropy)
    );
    let token = state
        .store
        .create_personal_access_token(
            browser.identity.id,
            &name,
            scopes,
            expires_at,
            &plaintext,
            session,
        )
        .await
        .map_err(|error| {
            eprintln!("could not create personal access token: {error:#}");
            failed()
        })?
        .ok_or_else(failed)?;
    Ok(private_response(
        (
            StatusCode::CREATED,
            Json(json!({ "token": token, "plain": plaintext })),
        )
            .into_response(),
    ))
}

async fn delete_token(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let actor = signed_mutation(&state, &headers).await?.1.identity;
    let id = id
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    if !state
        .store
        .delete_personal_access_token(actor.id, id)
        .await
        .map_err(store_error)?
    {
        return Err(api_error(StatusCode::NOT_FOUND, "not found"));
    }
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn audit_session_change(
    state: &AccountState,
    actor: &Identity,
    request: Request,
    action: &str,
    detail: Value,
) {
    let ip = request
        .extensions()
        .get::<ConnectInfo<SocketAddr>>()
        .map(|ConnectInfo(peer)| peer.ip().to_string())
        .unwrap_or_default();
    let user_agent = request
        .headers()
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let detail = detail.to_string();
    if let Err(error) = state
        .store
        .record_account_audit(actor, action, &ip, user_agent, &detail)
        .await
    {
        eprintln!("could not record session audit event: {error:#}");
    }
}

fn store_error(error: anyhow::Error) -> Response {
    eprintln!("account credential operation failed: {error:#}");
    api_error(
        StatusCode::INTERNAL_SERVER_ERROR,
        "account credential operation failed",
    )
}
