use std::{collections::BTreeSet, time::Duration};

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get, post},
};
use forged_store::{
    ExternalIdentity, IdentityLinkApproval, IdentityLinkError, IdentityLinkRequest,
    IdentityLoginMethod, SamlIdentityLinkRequest, SamlLinkClaim, SsoKind, SsoProviderDisplay,
};
use futures_util::{StreamExt, stream};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::http::{api_error, private_response, read_json};
use crate::oidc::Provider;
use crate::saml::{Provider as SamlProvider, VerifiedAssertion};

use super::{AccountState, oidc, request::limit_authentication, saml, session_cookie, unavailable};

use super::browser_credentials::{
    Credentials, signed_browser, signed_mutation, verify_credentials,
};

const LINK_PREFIX: &str = "link:";
const BODY_LIMIT: usize = 16 * 1024;

#[derive(Deserialize)]
struct LinkToken {
    token: String,
}

#[derive(Serialize)]
struct LinkProvider {
    kind: &'static str,
    #[serde(flatten)]
    provider: SsoProviderDisplay,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/account/identities", get(list))
        .route("/api/account/identities/{kind}/{name}/begin", post(begin))
        .route("/api/account/identities/preview", post(preview))
        .route("/api/account/identities/confirm", post(confirm))
        .route("/api/account/identities/{id}", delete(unlink))
        .layer(axum::middleware::map_response(no_store))
}

async fn list(State(state): State<AccountState>, headers: HeaderMap) -> Result<Response, Response> {
    let (_, browser) = signed_browser(&state, &headers).await?;
    let mut identities = state
        .store
        .list_external_identities(browser.identity.id)
        .await
        .map_err(unavailable)?;
    let available = login_methods(&state, &identities, None).await;
    for identity in &mut identities {
        identity.available = available
            .iter()
            .any(|method| method.provider == identity.provider && method.issuer == identity.issuer);
    }
    let mut providers: Vec<_> = match &state.oidc {
        Some(oidc) => oidc
            .providers()
            .await
            .map_err(unavailable)?
            .into_iter()
            .map(|provider| LinkProvider {
                kind: "oidc",
                provider,
            })
            .collect(),
        None => Vec::new(),
    };
    if let Some(saml) = &state.saml {
        providers.extend(
            saml.providers()
                .await
                .map_err(unavailable)?
                .into_iter()
                .map(|provider| LinkProvider {
                    kind: "saml",
                    provider,
                }),
        );
    }
    Ok(
        Json(json!({ "identities": identities, "providers": providers,
        "recent": browser.recent(), "totp_enabled": browser.totp_enabled }))
        .into_response(),
    )
}

async fn begin(
    State(state): State<AccountState>,
    Path((kind, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let redirect = match kind.as_str() {
        "oidc" => Some(oidc::redirect_uri(&state, &request, &name)?),
        "saml" => None,
        _ => {
            return Err(api_error(
                StatusCode::NOT_FOUND,
                "unsupported identity provider type",
            ));
        }
    };
    limit_authentication(&state, &request)?;
    let headers = request.headers().clone();
    let (session, browser) = signed_mutation(&state, &headers).await?;
    let credentials = read_json::<Option<Credentials>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let proof = verify_credentials(&state, &browser, credentials).await?;
    let token = oidc::random_secret()?;
    let Some(redirect) = redirect else {
        let saml = saml::service(&state)?;
        let _permit = saml.permit().ok_or_else(saml::busy)?;
        let provider = saml::resolve(saml, &name).await?;
        let (id, target) = provider.start().map_err(unavailable)?;
        let pending = SamlIdentityLinkRequest {
            proof,
            name,
            issuer: provider.issuer().to_owned(),
            display_name: provider.display_name.clone(),
            provider_tag: provider.tag.clone(),
        };
        state
            .store
            .save_saml_link_request(session, &id, &token, &pending, provider.version.as_ref())
            .await
            .map_err(link_error)?;
        return Ok(Json(json!({ "authorization_url": target.as_str() })).into_response());
    };
    let oidc = oidc::service(&state)?;
    let _permit = oidc.permit().ok_or_else(oidc::busy)?;
    let provider = oidc::resolve(oidc, &name).await?;
    let flow = oidc::new_flow(&provider, &redirect, "/account")?;
    let target = provider.authorize(&format!("{LINK_PREFIX}{token}"), &flow);
    let pending = IdentityLinkRequest {
        proof,
        name,
        issuer: provider.issuer().to_owned(),
        display_name: provider.display_name.clone(),
        flow,
    };
    state
        .store
        .save_identity_link_request(session, &token, &pending, provider.version.as_ref())
        .await
        .map_err(link_error)?;
    Ok(Json(json!({ "authorization_url": target.as_str() })).into_response())
}

pub(super) async fn oidc_callback(
    state: AccountState,
    name: String,
    input: oidc::Callback,
    request: Request,
) -> Result<Response, Response> {
    let token = input
        .state
        .as_deref()
        .and_then(|value| value.strip_prefix(LINK_PREFIX))
        .filter(|value| oidc::is_secret(value))
        .ok_or_else(not_found)?;
    let redirect = oidc::redirect_uri(&state, &request, &name)?;
    let (session, browser) = signed_browser(&state, request.headers()).await?;
    let oidc = oidc::service(&state)?;
    let _permit = oidc.permit().ok_or_else(oidc::busy)?;
    let pending = state
        .store
        .consume_identity_link_request(browser.identity.id, session, token)
        .await
        .map_err(link_error)?;
    if input.error.is_some() {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "identity provider declined the link",
        ));
    }
    let provider = oidc::resolve(oidc, &name).await?;
    if name != pending.name || provider.issuer() != pending.issuer {
        return Err(oidc::provider_changed());
    }
    let identity = oidc::exchange_identity(
        oidc,
        &name,
        &provider,
        input.code.as_deref(),
        &pending.flow,
        &redirect,
    )
    .await?;
    let approval = pending.approve(identity.sub, link_email(&identity.email));
    let token = oidc::random_secret()?;
    state
        .store
        .save_identity_link_approval(session, &token, &approval, provider.version.as_ref())
        .await
        .map_err(link_error)?;
    Ok(approval_redirect(&token))
}

pub(super) async fn saml_callback(
    state: &AccountState,
    name: &str,
    provider: &SamlProvider,
    link_token: &str,
    identity: VerifiedAssertion,
) -> Result<Response, Response> {
    let token = oidc::random_secret()?;
    state
        .store
        .approve_saml_identity_link(
            link_token,
            &token,
            SamlLinkClaim {
                name,
                issuer: provider.issuer(),
                provider_tag: &provider.tag,
                subject: identity.subject,
                email: link_email(&identity.email),
                version: provider.version.as_ref(),
            },
        )
        .await
        .map_err(link_error)?;
    Ok(approval_redirect(&token))
}

fn link_email(candidate: &str) -> String {
    let candidate = candidate.trim();
    if candidate.len() <= 254 && candidate.parse::<lettre::Address>().is_ok() {
        candidate.to_owned()
    } else {
        String::new()
    }
}

fn approval_redirect(token: &str) -> Response {
    (
        StatusCode::SEE_OTHER,
        [(header::LOCATION, format!("/account#identity-link={token}"))],
    )
        .into_response()
}

async fn preview(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let (_, _, approval) = read_approval(&state, request).await?;
    Ok(Json(json!({ "provider": approval.display_name, "email": approval.email })).into_response())
}

async fn confirm(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let context = limit_authentication(&state, &request)?;
    let (session, token, approval) = read_approval(&state, request).await?;
    let provider = match approval.kind {
        SsoKind::Oidc => {
            let oidc = oidc::service(&state)?;
            let _permit = oidc.permit().ok_or_else(oidc::busy)?;
            let provider = oidc::resolve(oidc, &approval.name).await?;
            if provider.tag != approval.provider_tag || provider.issuer() != approval.issuer {
                return Err(oidc::provider_changed());
            }
            login_method(SsoKind::Oidc.provider(&approval.name), provider)
        }
        SsoKind::Saml => {
            let saml = saml::service(&state)?;
            let _permit = saml.permit().ok_or_else(saml::busy)?;
            let provider = saml::resolve(saml, &approval.name).await?;
            if provider.tag != approval.provider_tag || provider.issuer() != approval.issuer {
                return Err(oidc::provider_changed());
            }
            saml_method(&approval.name, &provider)
        }
    };
    let identity = state
        .store
        .confirm_identity_link(&session, &token, &approval, &provider, context.as_context())
        .await
        .map_err(link_error)?;
    Ok((StatusCode::CREATED, Json(identity)).into_response())
}

async fn unlink(
    State(state): State<AccountState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let id: i64 = id.parse().ok().filter(|id| *id > 0).ok_or_else(not_found)?;
    let context = limit_authentication(&state, &request)?;
    let headers = request.headers().clone();
    let (session, browser) = signed_mutation(&state, &headers).await?;
    let credentials = read_json::<Option<Credentials>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let proof = verify_credentials(&state, &browser, credentials).await?;
    let identities = state
        .store
        .list_external_identities(browser.identity.id)
        .await
        .map_err(unavailable)?;
    let mut methods = login_methods(&state, &identities, Some(id)).await;
    if let Ok(Some(ldap)) = &state.ldap {
        methods.push(IdentityLoginMethod {
            provider: "ldap".to_owned(),
            issuer: ldap.issuer().to_owned(),
            version: None,
        });
    }
    let expired = session_cookie("", "Max-Age=0", context.secure)?;
    state
        .store
        .unlink_external_identity(session, &proof, id, methods, context.as_context())
        .await
        .map_err(link_error)?;
    Ok((StatusCode::NO_CONTENT, [(header::SET_COOKIE, expired)]).into_response())
}

async fn read_approval(
    state: &AccountState,
    request: Request,
) -> Result<(String, String, IdentityLinkApproval), Response> {
    let headers = request.headers().clone();
    let (session, browser) = signed_mutation(state, &headers).await?;
    let input: LinkToken = read_json(request, BODY_LIMIT).await?;
    if !oidc::is_secret(&input.token) {
        return Err(not_found());
    }
    let approval = state
        .store
        .read_identity_link_approval(browser.identity.id, session, &input.token)
        .await
        .map_err(link_error)?;
    Ok((session.to_owned(), input.token, approval))
}

async fn login_methods(
    state: &AccountState,
    identities: &[ExternalIdentity],
    excluded: Option<i64>,
) -> Vec<IdentityLoginMethod> {
    let names: BTreeSet<_> = identities
        .iter()
        .filter(|link| Some(link.id) != excluded && !link.issuer.is_empty())
        .filter_map(|link| {
            let (kind, name) = link.provider.split_once(':')?;
            let kind = match kind {
                "oidc" => SsoKind::Oidc,
                "saml" => SsoKind::Saml,
                _ => return None,
            };
            Some((kind, name.to_owned()))
        })
        .collect();
    let lookups = stream::iter(names)
        .map(|(kind, name)| async move {
            match kind {
                SsoKind::Oidc => {
                    let oidc = state.oidc.as_deref()?;
                    let _permit = oidc.permit()?;
                    let provider = oidc.resolve(&name).await.ok().flatten()?;
                    Some(login_method(SsoKind::Oidc.provider(&name), provider))
                }
                SsoKind::Saml => {
                    let saml = state.saml.as_deref()?;
                    let _permit = saml.permit()?;
                    let provider = saml.resolve(&name).await.ok().flatten()?;
                    Some(saml_method(&name, &provider))
                }
            }
        })
        .buffer_unordered(4);
    tokio::pin!(lookups);
    let mut methods = Vec::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while let Ok(Some(method)) = tokio::time::timeout_at(deadline, lookups.next()).await {
        methods.extend(method);
    }
    methods
}

fn saml_method(name: &str, provider: &SamlProvider) -> IdentityLoginMethod {
    IdentityLoginMethod {
        provider: SsoKind::Saml.provider(name),
        issuer: provider.issuer().to_owned(),
        version: provider.version.clone(),
    }
}

fn login_method(provider_key: String, provider: Provider) -> IdentityLoginMethod {
    IdentityLoginMethod {
        provider: provider_key,
        issuer: provider.issuer().to_owned(),
        version: provider.version,
    }
}

async fn no_store(response: Response) -> Response {
    private_response(response)
}

fn not_found() -> Response {
    api_error(
        StatusCode::NOT_FOUND,
        "identity or link request is unavailable or expired",
    )
}

fn link_error(error: IdentityLinkError) -> Response {
    match error {
        IdentityLinkError::NotFound => not_found(),
        IdentityLinkError::CredentialsChanged => api_error(
            StatusCode::CONFLICT,
            "sign in and verify your current credentials again",
        ),
        IdentityLinkError::ProviderChanged => oidc::provider_changed(),
        IdentityLinkError::SubjectInUse => api_error(
            StatusCode::CONFLICT,
            "this external identity cannot be linked to this account",
        ),
        IdentityLinkError::LastLoginMethod => api_error(
            StatusCode::CONFLICT,
            "link another enabled identity or verify an available local sign-in method before unlinking",
        ),
        IdentityLinkError::Maintenance => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        IdentityLinkError::Unavailable(error) => unavailable(error),
    }
}
