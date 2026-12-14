use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::get,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use forged_store::{OidcLoginState, SsoIdentityClaim, SsoKind, SsoLoginError};
use serde::Deserialize;
use url::Url;

use crate::{
    http::{api_error, private_response, public_urls, write_auth},
    oidc::{IdentityClaims, Oidc, Provider, safe_name},
};

use super::{
    AccountState, identity_links, request::limit_authentication, retry, session_cookie, unavailable,
};

const DEFAULT_RETURN: &str = "/repos";

#[derive(Deserialize)]
struct StartRequest {
    #[serde(rename = "return")]
    return_to: Option<String>,
}

#[derive(Deserialize)]
pub(super) struct Callback {
    pub code: Option<String>,
    pub state: Option<String>,
    pub error: Option<String>,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/auth/oidc/providers", get(providers))
        .route("/api/auth/oidc/{name}/start", get(start))
        .route("/api/auth/oidc/{name}/callback", get(callback))
        .layer(axum::middleware::map_response(oidc_headers))
}

async fn providers(State(state): State<AccountState>) -> Result<Response, Response> {
    let providers = service(&state)?.providers().await.map_err(unavailable)?;
    Ok(Json(providers).into_response())
}

async fn start(
    State(state): State<AccountState>,
    Path(name): Path<String>,
    Query(input): Query<StartRequest>,
    request: Request,
) -> Result<Response, Response> {
    limit_authentication(&state, &request)?;
    let oidc = service(&state)?;
    let _permit = oidc.permit().ok_or_else(busy)?;
    let redirect = redirect_uri(&state, &request, &name)?;
    let provider = resolve(oidc, &name).await?;
    let browser = browser_token(request.headers(), &redirect)
        .map(str::to_owned)
        .map_or_else(random_secret, Ok)?;
    let token = random_secret()?;
    let pending = new_flow(
        &provider,
        &redirect,
        safe_return(input.return_to.as_deref().unwrap_or_default()),
    )?;
    let mut response = redirect_response(provider.authorize(&token, &pending).as_str())?;
    response.headers_mut().append(
        header::SET_COOKIE,
        browser_cookie(&browser, &redirect, 300)?,
    );
    state
        .store
        .save_oidc_login(&name, &token, &browser, &pending)
        .await
        .map_err(unavailable)?;
    Ok(response)
}

async fn callback(
    State(state): State<AccountState>,
    Path(name): Path<String>,
    Query(input): Query<Callback>,
    request: Request,
) -> Result<Response, Response> {
    let info = limit_authentication(&state, &request)?;
    if input
        .state
        .as_deref()
        .is_some_and(|token| token.starts_with("link:"))
    {
        return identity_links::oidc_callback(state, name, input, request).await;
    }
    let provider_returned_error = input.error.is_some();
    let Some(state_token) = input.state.as_deref().filter(|token| is_secret(token)) else {
        return Err(state_mismatch());
    };
    let redirect = redirect_uri(&state, &request, &name)?;
    let Some(browser) = browser_token(request.headers(), &redirect) else {
        return Err(state_mismatch());
    };
    let oidc = service(&state)?;
    let _permit = oidc.permit().ok_or_else(busy)?;
    let pending = state
        .store
        .consume_oidc_login(&name, state_token, browser)
        .await
        .map_err(unavailable)?
        .ok_or_else(state_mismatch)?;
    if provider_returned_error {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "identity provider declined sign-in",
        ));
    }
    let provider = resolve(oidc, &name).await?;
    let identity = exchange_identity(
        oidc,
        &name,
        &provider,
        input.code.as_deref(),
        &pending,
        &redirect,
    )
    .await?;
    let email = identity.email.trim();
    let usable_email = email.len() <= 254 && email.parse::<lettre::Address>().is_ok();
    let session = state
        .store
        .complete_sso_login(
            SsoIdentityClaim {
                kind: SsoKind::Oidc,
                name: &name,
                issuer: provider.issuer(),
                subject: &identity.sub,
                username: &identity.preferred_username,
                new_account_email: usable_email.then_some(email),
                version: provider.version.as_ref(),
            },
            info.as_context(),
        )
        .await
        .map_err(login_error)?;

    let mut response = redirect_response(safe_return(&pending.return_to))?;
    let expires = session.expires_at.strftime("%a, %d %b %Y %H:%M:%S GMT");
    response.headers_mut().append(
        header::SET_COOKIE,
        session_cookie(&session.token, &format!("Expires={expires}"), info.secure)?,
    );
    response
        .headers_mut()
        .append(header::SET_COOKIE, browser_cookie("", &redirect, 0)?);
    write_auth::seed_browser_cookie(request.headers(), info.secure, response)
}

pub(super) struct RedirectUri {
    uri: Url,
    cookie_name: String,
    cookie_path: String,
    secure: bool,
}

pub(super) fn redirect_uri(
    state: &AccountState,
    request: &Request,
    name: &str,
) -> Result<RedirectUri, Response> {
    if !safe_name(name) {
        return Err(unknown_provider());
    }
    let mut uri = public_urls::http_url(&state.config.public_url)
        .or_else(|| {
            state
                .transport
                .origin(request)
                .and_then(|origin| Url::parse(&origin.ascii_serialization()).ok())
        })
        .ok_or_else(|| {
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "OIDC requires a valid site URL",
            )
        })?;
    let base = uri.path().trim_end_matches('/');
    let provider_path = format!("{base}/api/auth/oidc/{name}");
    if provider_path.contains(';') {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "invalid OIDC site URL path",
        ));
    }
    uri.set_path(&format!("{provider_path}/callback"));
    let secure = uri.scheme() == "https";
    let (cookie_name, cookie_path) = if secure {
        (format!("__Host-forged_oidc_{name}"), "/".to_owned())
    } else {
        (format!("forged_oidc_{name}"), provider_path)
    };
    Ok(RedirectUri {
        uri,
        cookie_name,
        cookie_path,
        secure,
    })
}

fn browser_cookie(
    value: &str,
    redirect: &RedirectUri,
    max_age: u16,
) -> Result<HeaderValue, Response> {
    let secure = if redirect.secure { "; Secure" } else { "" };
    HeaderValue::from_str(&format!(
        "{}={value}; Path={}; Max-Age={max_age}; HttpOnly; SameSite=Lax{secure}",
        redirect.cookie_name, redirect.cookie_path
    ))
    .map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not issue OIDC browser cookie",
        )
    })
}

fn browser_token<'a>(
    headers: &'a axum::http::HeaderMap,
    redirect: &RedirectUri,
) -> Option<&'a str> {
    write_auth::cookie(headers, &redirect.cookie_name).filter(|token| is_secret(token))
}

pub(super) fn is_secret(token: &str) -> bool {
    token.len() == 43
        && token
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_'))
}

pub(super) fn random_secret() -> Result<String, Response> {
    let mut entropy = [0; 32];
    getrandom::fill(&mut entropy).map_err(|_| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not generate OIDC challenge",
        )
    })?;
    Ok(URL_SAFE_NO_PAD.encode(entropy))
}

pub(super) fn safe_return(value: &str) -> &str {
    let value = value.trim();
    if value.starts_with('/')
        && !value.starts_with("//")
        && value.len() <= 2048
        && value.is_ascii()
        && !value
            .bytes()
            .any(|byte| byte.is_ascii_control() || byte == b'\\' || byte == b' ')
    {
        value
    } else {
        DEFAULT_RETURN
    }
}

fn redirect_response(address: &str) -> Result<Response, Response> {
    let target = HeaderValue::from_str(address)
        .map_err(|_| api_error(StatusCode::SERVICE_UNAVAILABLE, "invalid OIDC redirect"))?;
    Ok((StatusCode::FOUND, [(header::LOCATION, target)]).into_response())
}

async fn oidc_headers(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    private_response(response)
}

pub(super) fn service(state: &AccountState) -> Result<&Oidc, Response> {
    state.oidc.as_deref().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "OIDC configuration unavailable",
        )
    })
}

pub(super) async fn resolve(oidc: &Oidc, name: &str) -> Result<Provider, Response> {
    oidc.resolve(name)
        .await
        .map_err(|error| {
            eprintln!("OIDC configuration unavailable for {name}: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "OIDC configuration unavailable",
            )
        })?
        .ok_or_else(unknown_provider)
}

pub(super) fn busy() -> Response {
    retry(
        StatusCode::SERVICE_UNAVAILABLE,
        "OIDC authentication is busy",
    )
}

fn unknown_provider() -> Response {
    api_error(StatusCode::NOT_FOUND, "unknown provider")
}

fn state_mismatch() -> Response {
    api_error(
        StatusCode::FORBIDDEN,
        "OIDC challenge is invalid or expired",
    )
}

pub(super) fn provider_changed() -> Response {
    api_error(
        StatusCode::CONFLICT,
        "SSO provider changed, start login again",
    )
}

pub(super) fn login_error(error: SsoLoginError) -> Response {
    match error {
        SsoLoginError::IdentityUnavailable => {
            api_error(StatusCode::FORBIDDEN, "external identity is unavailable")
        }
        SsoLoginError::ProviderChanged => provider_changed(),
        SsoLoginError::EmailInUse => api_error(
            StatusCode::CONFLICT,
            "this email belongs to an existing account; link the identity from Account settings",
        ),
        SsoLoginError::Maintenance => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        SsoLoginError::Unavailable(error) => unavailable(error),
    }
}

pub(super) fn new_flow(
    provider: &Provider,
    redirect: &RedirectUri,
    return_to: &str,
) -> Result<OidcLoginState, Response> {
    Ok(OidcLoginState {
        provider_tag: provider.tag.clone(),
        redirect_uri: redirect.uri.to_string(),
        nonce: random_secret()?,
        code_verifier: random_secret()?,
        return_to: return_to.to_owned(),
    })
}

pub(super) async fn exchange_identity(
    oidc: &Oidc,
    name: &str,
    provider: &Provider,
    code: Option<&str>,
    flow: &OidcLoginState,
    redirect: &RedirectUri,
) -> Result<IdentityClaims, Response> {
    if redirect.uri.as_str() != flow.redirect_uri || provider.tag != flow.provider_tag {
        return Err(provider_changed());
    }
    let code = code
        .filter(|value| !value.is_empty() && value.len() <= 8192)
        .ok_or_else(|| {
            api_error(
                StatusCode::BAD_REQUEST,
                "missing or invalid authorization code",
            )
        })?;
    oidc.exchange(provider, code, flow).await.map_err(|_| {
        eprintln!("OIDC exchange rejected for provider {name}");
        api_error(StatusCode::BAD_GATEWAY, "external authentication failed")
    })
}
