use std::{future::Future, net::IpAddr};

use axum::{
    extract::Request,
    http::{HeaderMap, StatusCode, header},
    response::Response,
};
use forged_store::LoginContext;

use crate::http::{api_error, write_auth};

use super::{AccountState, retry, unavailable};

pub(super) struct RequestLoginContext {
    address: Option<IpAddr>,
    ip: String,
    user_agent: String,
    pub(super) secure: bool,
    pub(super) maintenance_admin: Option<i64>,
}

impl RequestLoginContext {
    pub(super) fn as_context(&self) -> LoginContext<'_> {
        LoginContext {
            ip: &self.ip,
            user_agent: &self.user_agent,
        }
    }
}

pub(super) fn public_attempt<'a>(
    state: &'a AccountState,
    request: &Request,
) -> impl Future<Output = Result<RequestLoginContext, Response>> + Send + use<'a> {
    let context = authentication_attempt(state, request);
    let headers = request.headers().clone();
    async move {
        let mut context = context?;
        if state
            .store
            .storage_maintenance_message()
            .await
            .map_err(unavailable)?
            .is_some()
        {
            let actor = write_auth::identify(&state.store, &headers)
                .await?
                .map(|(actor, _)| actor)
                .filter(|actor| actor.is_admin)
                .ok_or_else(|| {
                    api_error(
                        StatusCode::SERVICE_UNAVAILABLE,
                        "Forge is in maintenance mode",
                    )
                })?;
            context.maintenance_admin = Some(actor.id);
        }
        Ok(context)
    }
}

pub(super) fn authentication_attempt(
    state: &AccountState,
    request: &Request,
) -> Result<RequestLoginContext, Response> {
    allow_browser_request(request.headers(), state.transport.origin(request).as_ref())?;
    limit_authentication(state, request)
}

pub(super) fn limit_authentication(
    state: &AccountState,
    request: &Request,
) -> Result<RequestLoginContext, Response> {
    let context = login_context(state, request);
    if !state.attempts.take(context.address) {
        return Err(retry(StatusCode::TOO_MANY_REQUESTS, "rate limit exceeded"));
    }
    Ok(context)
}

fn allow_browser_request(
    headers: &HeaderMap,
    expected_origin: Option<&url::Origin>,
) -> Result<(), Response> {
    let site = headers
        .get("sec-fetch-site")
        .and_then(|value| value.to_str().ok());
    let forbidden = || api_error(StatusCode::FORBIDDEN, "cross-origin account request");
    if site.is_some_and(|value| !matches!(value, "same-origin" | "none")) {
        return Err(forbidden());
    }
    if !crate::http::write_auth::valid_request_origin(headers, expected_origin) {
        return Err(forbidden());
    }
    // Browser forms cannot send application/json across origins. Preserve
    // JSON API clients that don't send browser metadata.
    if (site.is_some() || headers.contains_key(header::ORIGIN))
        && !headers
            .get(header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .is_some_and(|value| {
                value
                    .split(';')
                    .next()
                    .is_some_and(|ty| ty.trim().eq_ignore_ascii_case("application/json"))
            })
    {
        return Err(api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected application/json",
        ));
    }
    Ok(())
}

pub(super) fn login_context(state: &AccountState, request: &Request) -> RequestLoginContext {
    let headers = request.headers();
    let address = state.transport.client_ip(request);
    let secure = state.transport.secure(request);
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
        .chars()
        .filter(|ch| !ch.is_control())
        .take(1024)
        .collect();
    RequestLoginContext {
        address,
        ip: address.map(|addr| addr.to_string()).unwrap_or_default(),
        user_agent,
        secure,
        maintenance_admin: None,
    }
}
