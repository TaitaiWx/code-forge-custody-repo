use std::sync::Arc;

use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Path, Query, Request, State},
    http::{HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{SamlRequestState, SsoIdentityClaim, SsoKind};
use serde::Deserialize;

use crate::{
    http::{api_error, private_response, write_auth},
    saml::{Provider, SamlService},
};

use super::{
    AccountState, identity_links, oidc, request::limit_authentication, retry, session_cookie,
    unavailable,
};

const FORM_LIMIT: usize = 2 * 1024 * 1024;

#[derive(Deserialize)]
struct StartRequest {
    #[serde(alias = "return")]
    return_to: Option<String>,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/auth/saml/providers", get(providers))
        .route("/api/auth/saml/{name}/metadata", get(metadata))
        .route("/api/auth/saml/{name}/start", get(start))
        .route("/api/auth/saml/{name}/acs", post(consume))
        .layer(axum::middleware::map_response(saml_headers))
}

async fn providers(State(state): State<AccountState>) -> Result<Response, Response> {
    Ok(Json(service(&state)?.providers().await.map_err(unavailable)?).into_response())
}

async fn metadata(
    State(state): State<AccountState>,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    limit_authentication(&state, &request)?;
    let saml = service(&state)?;
    let _permit = saml.permit().ok_or_else(busy)?;
    let provider = resolve(saml, &name).await?;
    Ok((
        [(header::CONTENT_TYPE, "application/samlmetadata+xml")],
        provider.metadata_xml().to_owned(),
    )
        .into_response())
}

async fn start(
    State(state): State<AccountState>,
    Path(name): Path<String>,
    Query(input): Query<StartRequest>,
    request: Request,
) -> Result<Response, Response> {
    limit_authentication(&state, &request)?;
    let saml = service(&state)?;
    let _permit = saml.permit().ok_or_else(busy)?;
    let provider = resolve(saml, &name).await?;
    let (id, target) = provider.start().map_err(unavailable)?;
    let response = redirect(StatusCode::FOUND, target.as_str())?;
    let pending = SamlRequestState {
        return_to: oidc::safe_return(input.return_to.as_deref().unwrap_or_default()).to_owned(),
        link_token: String::new(),
    };
    if !state
        .store
        .save_saml_request(&name, &id, &pending, provider.version.as_ref())
        .await
        .map_err(unavailable)?
    {
        return Err(oidc::provider_changed());
    }
    Ok(response)
}

async fn consume(
    State(state): State<AccountState>,
    Path(name): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let info = limit_authentication(&state, &request)?;
    let request_headers = request.headers().clone();
    let form = posted_response(request).await?;
    let saml = service(&state)?;
    let permit = saml.permit().ok_or_else(busy)?;
    let provider = resolve(saml, &name).await?;
    if provider.acs.scheme() == "https" && !info.secure {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "SAML requires the configured HTTPS endpoint",
        ));
    }
    let verifier = provider.clone();
    let (assertion, relay) = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        verifier
            .verify(&form.response, form.relay.as_deref())
            .map(|assertion| (assertion, form.relay))
    })
    .await
    .map_err(|error| unavailable(error.into()))?
    .map_err(|_| invalid_response())?;
    let claim = state
        .store
        .claim_saml_assertions(
            &name,
            assertion.request_id.as_deref(),
            &assertion.assertions,
            provider.version.as_ref(),
        )
        .await
        .map_err(unavailable)?
        .ok_or_else(invalid_response)?;
    if !claim.link_token.is_empty() {
        return identity_links::saml_callback(
            &state,
            &name,
            &provider,
            &claim.link_token,
            assertion,
        )
        .await;
    }
    let email = assertion.email.trim();
    let usable_email = email.len() <= 254 && email.parse::<lettre::Address>().is_ok();
    let session = state
        .store
        .complete_sso_login(
            SsoIdentityClaim {
                kind: SsoKind::Saml,
                name: &name,
                issuer: provider.issuer(),
                subject: &assertion.subject,
                username: &assertion.username,
                new_account_email: usable_email.then_some(email),
                version: provider.version.as_ref(),
            },
            info.as_context(),
        )
        .await
        .map_err(oidc::login_error)?;

    let return_to = if assertion.request_id.is_some() {
        &claim.return_to
    } else {
        relay.as_deref().unwrap_or_default()
    };
    let mut response = redirect(StatusCode::SEE_OTHER, oidc::safe_return(return_to))?;
    let expires = session.expires_at.strftime("%a, %d %b %Y %H:%M:%S GMT");
    response.headers_mut().append(
        header::SET_COOKIE,
        session_cookie(&session.token, &format!("Expires={expires}"), info.secure)?,
    );
    write_auth::seed_browser_cookie(&request_headers, info.secure, response)
}

struct PostedResponse {
    response: String,
    relay: Option<String>,
}

async fn posted_response(request: Request) -> Result<PostedResponse, Response> {
    let content_type = request
        .headers()
        .get(header::CONTENT_TYPE)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.split(';').next())
        .is_some_and(|value| {
            value
                .trim()
                .eq_ignore_ascii_case("application/x-www-form-urlencoded")
        });
    if !content_type {
        return Err(api_error(
            StatusCode::UNSUPPORTED_MEDIA_TYPE,
            "expected a SAML form response",
        ));
    }
    let body = to_bytes(request.into_body(), FORM_LIMIT)
        .await
        .map_err(|_| {
            api_error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "SAML response size exceeds limit",
            )
        })?;
    let mut response = None;
    let mut relay = None;
    for (key, value) in url::form_urlencoded::parse(&body) {
        let slot = match key.as_ref() {
            "SAMLResponse" => &mut response,
            "RelayState" => &mut relay,
            _ => continue,
        };
        if slot.replace(value.into_owned()).is_some() {
            return Err(invalid_response());
        }
    }
    let response = response
        .filter(|value| !value.is_empty())
        .ok_or_else(invalid_response)?;
    Ok(PostedResponse { response, relay })
}

fn redirect(status: StatusCode, target: &str) -> Result<Response, Response> {
    let location = HeaderValue::from_str(target)
        .map_err(|_| api_error(StatusCode::SERVICE_UNAVAILABLE, "invalid SAML redirect"))?;
    Ok((status, [(header::LOCATION, location)]).into_response())
}

pub(super) fn service(state: &AccountState) -> Result<&SamlService, Response> {
    state.saml.as_deref().ok_or_else(|| {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "SAML configuration unavailable",
        )
    })
}

pub(super) async fn resolve(saml: &SamlService, name: &str) -> Result<Arc<Provider>, Response> {
    saml.resolve(name)
        .await
        .map_err(|error| {
            eprintln!("SAML configuration unavailable for {name}: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "SAML configuration unavailable",
            )
        })?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "unknown provider"))
}

pub(super) fn busy() -> Response {
    retry(
        StatusCode::SERVICE_UNAVAILABLE,
        "SAML authentication is busy",
    )
}

fn invalid_response() -> Response {
    api_error(StatusCode::BAD_REQUEST, "SAML authentication failed")
}

async fn saml_headers(mut response: Response) -> Response {
    response.headers_mut().insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    private_response(response)
}
