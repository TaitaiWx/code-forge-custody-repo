use std::{
    net::{IpAddr, SocketAddr},
    sync::Arc,
};

use axum::{
    extract::{ConnectInfo, Request, State},
    http::{HeaderMap, HeaderValue, StatusCode, header},
    middleware::Next,
    response::Response,
};
use forged_store::{AccountCredential, Identity, PullRequestError, ReadableRepository, Store};
use hmac::digest::CtOutput;
use ipnet::IpNet;
use sha2::{Digest, Sha256};
use url::Url;

use super::{api_error, private_response, public_urls, repository::RepositoryState};

pub(super) const CSRF_COOKIE: &str = "forged_csrf";
const CSRF_HEADER: &str = "x-csrf-token";
pub(super) const SESSION_COOKIE: &str = "forged_session";

#[derive(Clone)]
pub(crate) struct BrowserTransport {
    public_url: Option<Url>,
    trusted: Arc<[IpNet]>,
}

impl BrowserTransport {
    pub(crate) fn new(config: &crate::Config) -> Self {
        Self {
            public_url: public_urls::http_url(&config.public_url),
            trusted: config
                .trusted_proxy_cidrs
                .iter()
                .filter_map(|value| value.parse().ok())
                .collect::<Vec<_>>()
                .into(),
        }
    }

    pub(super) fn peer(request: &Request) -> Option<IpAddr> {
        request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(addr)| addr.ip().to_canonical())
    }

    fn trust(&self, address: IpAddr) -> bool {
        self.trusted.iter().any(|prefix| prefix.contains(&address))
    }

    pub(super) fn client_ip(&self, request: &Request) -> Option<IpAddr> {
        let peer = Self::peer(request);
        if peer.is_some_and(|addr| self.trust(addr)) {
            forwarded_ip(request.headers(), |addr| self.trust(addr)).or(peer)
        } else {
            peer
        }
    }

    pub(super) fn secure(&self, request: &Request) -> bool {
        if let Some(url) = &self.public_url {
            return url.scheme() == "https";
        }
        Self::peer(request).is_some_and(|address| self.trust(address))
            && forwarded(request.headers(), "x-forwarded-proto") == Some("https")
    }

    pub(super) fn configured_origin(&self) -> Option<url::Origin> {
        self.public_url.as_ref().map(Url::origin)
    }

    pub(super) fn origin(&self, request: &Request) -> Option<url::Origin> {
        if let Some(origin) = self.configured_origin() {
            return Some(origin);
        }
        let mut server = public_urls::request_base(request.uri(), request.headers())?;
        if Self::peer(request).is_some_and(|address| self.trust(address)) {
            let scheme = if self.secure(request) {
                "https"
            } else {
                "http"
            };
            if let Some(host) = forwarded(request.headers(), "x-forwarded-host") {
                let authority = host.parse::<axum::http::uri::Authority>().ok()?;
                server = public_urls::http_url(&format!("{scheme}://{authority}"))?;
            } else {
                server.set_scheme(scheme).ok()?;
            }
        }
        Some(server.origin())
    }
}

fn forwarded_ip(headers: &HeaderMap, trusted: impl Fn(IpAddr) -> bool) -> Option<IpAddr> {
    let mut chain = Vec::new();
    for value in headers.get_all("x-forwarded-for") {
        for address in value.to_str().ok()?.split(',') {
            if chain.len() == 32 {
                return None;
            }
            chain.push(address.trim().parse::<IpAddr>().ok()?.to_canonical());
        }
    }
    chain
        .iter()
        .rev()
        .copied()
        .find(|addr| !trusted(*addr))
        .or_else(|| chain.first().copied())
}

fn forwarded<'a>(headers: &'a HeaderMap, name: &'static str) -> Option<&'a str> {
    headers
        .get(name)?
        .to_str()
        .ok()?
        .split(',')
        .next()
        .map(str::trim)
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Credential {
    Pat,
    Session,
}

impl Credential {
    pub(super) fn account(self, headers: &HeaderMap) -> Option<AccountCredential<'_>> {
        match self {
            Self::Pat => bearer_token(headers).map(AccountCredential::PersonalToken),
            Self::Session => session_token(headers).map(AccountCredential::BrowserSession),
        }
    }
}

#[derive(Clone)]
pub(in crate::http) struct RequestIdentity(pub(super) Option<(Identity, Credential)>);

impl axum::extract::FromRequestParts<RepositoryState> for RequestIdentity {
    type Rejection = Response;

    async fn from_request_parts(
        parts: &mut axum::http::request::Parts,
        state: &RepositoryState,
    ) -> Result<Self, Response> {
        Self::resolve(parts.extensions.remove::<Self>(), state, &parts.headers).await
    }
}

pub(super) async fn identify(
    store: &Store,
    headers: &HeaderMap,
) -> Result<Option<(Identity, Credential)>, Response> {
    if headers.contains_key(header::AUTHORIZATION) {
        let Some(bearer) = bearer_token(headers) else {
            return Ok(None);
        };
        return Ok(store
            .identity_for_token(bearer)
            .await
            .map_err(auth_unavailable)?
            .map(|actor| (actor, Credential::Pat)));
    }
    if let Some(token) = session_token(headers)
        && let Some(actor) = store
            .identity_for_session(token)
            .await
            .map_err(auth_unavailable)?
    {
        return Ok(Some((actor, Credential::Session)));
    }
    Ok(None)
}

pub(super) fn bearer_token(headers: &HeaderMap) -> Option<&[u8]> {
    authorization_value(headers)?.strip_prefix(b"Bearer ")
}

pub(super) fn authorization_value(headers: &HeaderMap) -> Option<&[u8]> {
    let mut values = headers.get_all(header::AUTHORIZATION).iter();
    values
        .next()
        .filter(|_| values.next().is_none())
        .map(HeaderValue::as_bytes)
}

pub(super) fn valid_request_origin(headers: &HeaderMap, expected: Option<&url::Origin>) -> bool {
    let mut origins = headers.get_all(header::ORIGIN).iter();
    let Some(origin) = origins.next() else {
        return true;
    };
    origins.next().is_none()
        && origin
            .to_str()
            .ok()
            .and_then(|value| Url::parse(value).ok())
            .is_some_and(|url| {
                url.path() == "/"
                    && url.username().is_empty()
                    && url.password().is_none()
                    && url.query().is_none()
                    && url.fragment().is_none()
                    && Some(&url.origin()) == expected
            })
}

pub(super) async fn require_mutation(
    store: &Store,
    actor: &Identity,
    credential: Credential,
    headers: &HeaderMap,
) -> Result<(), Response> {
    verify_method(credential, headers)?;
    if !actor.is_admin {
        check_maintenance(
            store
                .storage_maintenance_message()
                .await
                .map_err(auth_unavailable)?
                .is_some(),
        )?;
    }
    Ok(())
}

fn verify_method(method: Credential, headers: &HeaderMap) -> Result<(), Response> {
    if method == Credential::Session {
        verify_csrf(headers)?;
    }
    Ok(())
}

fn check_maintenance(active: bool) -> Result<(), Response> {
    if active {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ));
    }
    Ok(())
}

pub(super) async fn authorize_repository_read_mutation<'a>(
    state: &RepositoryState,
    headers: &'a HeaderMap,
    owner: &str,
    name: &str,
) -> Result<(ReadableRepository, Identity, AccountCredential<'a>), Response> {
    let identity = RequestIdentity(identify(&state.store, headers).await?);
    let mutation = identity
        .repository_mutation(state, headers, owner, name)
        .await?;
    Ok((mutation.repository, mutation.actor, mutation.credential))
}

pub(super) struct RepositoryMutation<'a> {
    pub(super) actor: Identity,
    pub(super) credential: AccountCredential<'a>,
    pub(super) repository: ReadableRepository,
    pub(super) pool_wait: std::time::Duration,
    pub(super) query: std::time::Duration,
}

impl RequestIdentity {
    pub(super) async fn resolve(
        cached: Option<Self>,
        state: &RepositoryState,
        headers: &HeaderMap,
    ) -> Result<Self, Response> {
        match cached {
            Some(identity) => Ok(identity),
            None => identify(&state.store, headers).await.map(Self),
        }
    }

    pub(super) async fn repository_mutation<'a>(
        self,
        state: &RepositoryState,
        headers: &'a HeaderMap,
        owner: &str,
        name: &str,
    ) -> Result<RepositoryMutation<'a>, Response> {
        let unauthorized = || api_error(StatusCode::UNAUTHORIZED, "unauthorized");
        let (actor, method) = self.0.ok_or_else(unauthorized)?;
        verify_method(method, headers)?;
        let credential = method.account(headers).ok_or_else(unauthorized)?;
        let error = |err| super::repository::access_error(err, false);
        crate::git_access::validate(owner, name).map_err(error)?;
        let access = state
            .store
            .repository_mutation_access(owner, name, actor.id)
            .await
            .map_err(auth_unavailable)?;
        check_maintenance(!actor.is_admin && access.maintenance)?;
        let repository = crate::git_access::access(Ok(access.read)).map_err(error)?;
        Ok(RepositoryMutation {
            repository,
            actor,
            credential,
            pool_wait: access.pool_wait,
            query: access.query,
        })
    }
}

pub(super) fn repository_discussion_error(
    error: PullRequestError,
    missing: &'static str,
    unavailable: &'static str,
) -> Response {
    use PullRequestError::*;
    use axum::{Json, response::IntoResponse};
    let (status, message) = match error {
        NotFound => (StatusCode::NOT_FOUND, missing),
        Changed => (StatusCode::CONFLICT, "repository changed; reload and retry"),
        Forbidden => (StatusCode::FORBIDDEN, "forbidden"),
        Unauthorized => (StatusCode::UNAUTHORIZED, "unauthorized"),
        Archived => (StatusCode::FORBIDDEN, "repository is archived"),
        InvalidState => (StatusCode::BAD_REQUEST, "invalid issue state"),
        Maintenance(text) => {
            return private_response(
                (
                    StatusCode::SERVICE_UNAVAILABLE,
                    Json(serde_json::json!({"error": text})),
                )
                    .into_response(),
            );
        }
        Unavailable(error) => {
            eprintln!("{unavailable}: {error:#}");
            (StatusCode::SERVICE_UNAVAILABLE, unavailable)
        }
    };
    api_error(status, message)
}

pub(super) fn seed_cookie(
    headers: &HeaderMap,
    public_url: &str,
    response: Response,
) -> Result<Response, Response> {
    let secure = public_urls::http_url(public_url).is_some_and(|url| url.scheme() == "https");
    seed_browser_cookie(headers, secure, response)
}

pub(super) fn seed_browser_cookie(
    headers: &HeaderMap,
    secure: bool,
    mut response: Response,
) -> Result<Response, Response> {
    if cookie(headers, CSRF_COOKIE).is_some() {
        return Ok(response);
    }
    let unavailable = || {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not issue CSRF token",
        )
    };
    let mut entropy = [0; 24];
    getrandom::fill(&mut entropy).map_err(|_| unavailable())?;
    let secure = if secure { "; Secure" } else { "" };
    let cookie = HeaderValue::from_str(&format!(
        "{CSRF_COOKIE}={}; Path=/; Max-Age=2592000; SameSite=Lax{secure}",
        hex::encode(entropy),
    ))
    .map_err(|_| unavailable())?;
    response.headers_mut().append(header::SET_COOKIE, cookie);
    Ok(private_response(response))
}

pub(crate) async fn bootstrap_health_csrf(
    State(transport): State<BrowserTransport>,
    request: Request,
    next: Next,
) -> Response {
    if request.uri().path() != "/api/health" {
        return next.run(request).await;
    }
    let headers = request.headers().clone();
    let secure = transport.secure(&request);
    let response = private_response(next.run(request).await);
    match seed_browser_cookie(&headers, secure, response) {
        Ok(response) | Err(response) => response,
    }
}

pub(super) fn verify_csrf(headers: &HeaderMap) -> Result<(), Response> {
    let mut provided = headers.get_all(CSRF_HEADER).iter();
    let value = provided
        .next()
        .filter(|_| provided.next().is_none())
        .filter(|value| !value.is_empty())
        .ok_or_else(|| api_error(StatusCode::FORBIDDEN, "missing X-CSRF-Token header"))?;
    let rejected = || api_error(StatusCode::FORBIDDEN, "csrf token mismatch");
    let expected = cookie(headers, CSRF_COOKIE).ok_or_else(rejected)?;
    if CtOutput::<Sha256>::new(Sha256::digest(expected))
        != CtOutput::<Sha256>::new(Sha256::digest(value.as_bytes()))
    {
        return Err(rejected());
    }
    Ok(())
}

pub(super) fn session_token(headers: &HeaderMap) -> Option<&str> {
    cookie(headers, SESSION_COOKIE)
}

pub(super) fn cookie<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let mut found = None;
    for header in headers.get_all(header::COOKIE) {
        let Ok(value) = header.to_str() else { continue };
        for (key, value) in value
            .split(';')
            .filter_map(|pair| pair.trim().split_once('='))
        {
            if key != name {
                continue;
            }
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|value| value.strip_suffix('"'))
                .unwrap_or(value);
            if found.is_some() || value.is_empty() || value.contains('"') {
                return None;
            }
            found = Some(value);
        }
    }
    found
}

fn auth_unavailable(error: anyhow::Error) -> Response {
    eprintln!("HTTP write authorization unavailable: {error:#}");
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "authentication unavailable",
    )
}
