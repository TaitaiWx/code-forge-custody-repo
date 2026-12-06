use std::collections::BTreeMap;

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use forged_store::{
    SsoProviderDefinition, SsoProviderDisplay, SsoProviderMutation, SsoProviderSummary,
    SsoProviderWriteError,
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::{
    Config, ci_secret_crypto,
    http::{api_error, private_response, read_json, write_auth},
};

use super::{
    AccountState, admin_only, oidc, request::login_context, saml, site_admin, unauthorized,
    unavailable,
};

const BODY_LIMIT: usize = 256 * 1024;

#[derive(Serialize)]
struct ProviderSummary {
    #[serde(flatten)]
    provider: SsoProviderSummary,
    source: &'static str,
}

#[derive(Deserialize)]
struct SaveProvider {
    kind: String,
    name: String,
    #[serde(default)]
    display_name: String,
    config: Value,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route("/api/admin/sso/providers", get(list).post(save))
        .route("/api/admin/sso/providers/{kind}/{name}", delete(remove))
}

async fn list(State(state): State<AccountState>, headers: HeaderMap) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let rows = state
        .store
        .sso_provider_summaries()
        .await
        .map_err(unavailable)?;
    let mut summary: BTreeMap<_, _> = rows
        .into_iter()
        .map(|row| {
            (
                (row.kind.clone(), row.labels.name.clone()),
                ProviderSummary {
                    provider: row,
                    source: "db",
                },
            )
        })
        .collect();
    for (kind, names) in [
        ("oidc", &state.config.oidc_providers),
        ("saml", &state.config.saml_providers),
    ] {
        for name in names.iter().filter(|name| crate::oidc::safe_name(name)) {
            let display_name = if kind == "oidc" {
                state.config.oidc_provider_env(name).display_name
            } else {
                state.config.saml_provider_env(name).display_name
            };
            let display_name = if display_name.is_empty() {
                name.clone()
            } else {
                display_name
            };
            summary.insert(
                (kind.to_owned(), name.clone()),
                ProviderSummary {
                    provider: SsoProviderSummary {
                        kind: kind.to_owned(),
                        labels: SsoProviderDisplay {
                            name: name.clone(),
                            display_name,
                        },
                    },
                    source: "env",
                },
            );
        }
    }
    Ok(private_response(
        Json(summary.into_values().collect::<Vec<_>>()).into_response(),
    ))
}

async fn save(State(state): State<AccountState>, request: Request) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (actor, method) = site_admin(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let context = login_context(&state, &request);
    let input: SaveProvider = read_json(request, BODY_LIMIT).await?;
    let kind = provider_kind(&input.kind)?;
    let name = input.name.trim();
    if !valid_name(name) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "name must match [a-z0-9_-]+ (1-32 chars)",
        ));
    }
    if input.display_name.contains('\0') {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid provider display name",
        ));
    }
    require_database_provider(&state.config, kind, name)?;
    // The request body can take time to arrive. Check the same credential
    // again before making any outbound discovery request.
    let (current_actor, current_method) = site_admin(&state, &headers).await?;
    if current_actor.id != actor.id || current_method != method {
        return Err(admin_only());
    }
    let expected = state
        .store
        .sso_provider_version(kind, name)
        .await
        .map_err(unavailable)?;
    let data = if kind == "saml" {
        let service = saml::service(&state)?;
        let _slot = service.permit().ok_or_else(saml::busy)?;
        service.validate_provider_config(name, input.config).await
    } else {
        let service = oidc::service(&state)?;
        let _slot = service.permit().ok_or_else(oidc::busy)?;
        service.validate_provider_config(input.config).await
    }
    .map_err(|error| {
        private_response(
            (
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": error.to_string() })),
            )
                .into_response(),
        )
    })?;
    let key = ci_secret_crypto::load_key(&state.config.data_dir)
        .await
        .map_err(unavailable)?;
    let encrypted = ci_secret_crypto::encrypt(&key, &data).map_err(unavailable)?;
    let id = state
        .store
        .mutate_sso_provider(
            actor.id,
            credential,
            kind,
            name,
            SsoProviderMutation::Save(SsoProviderDefinition {
                display_name: &input.display_name,
                encrypted_config: encrypted.as_bytes(),
                expected: expected.as_ref(),
            }),
            context.as_context(),
        )
        .await
        .map_err(write_error)?;
    Ok(private_response(
        (
            StatusCode::CREATED,
            Json(json!({ "id": id, "kind": kind, "name": name })),
        )
            .into_response(),
    ))
}

async fn remove(
    State(state): State<AccountState>,
    Path((kind, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers();
    let (actor, method) = site_admin(&state, headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, headers).await?;
    let credential = method.account(headers).ok_or_else(unauthorized)?;
    let kind = provider_kind(&kind)?;
    require_database_provider(&state.config, kind, &name)?;
    if !crate::oidc::safe_name(&name) {
        return Err(not_found());
    }
    let expected = state
        .store
        .sso_provider_version(kind, &name)
        .await
        .map_err(unavailable)?
        .ok_or_else(not_found)?;
    let context = login_context(&state, &request);
    state
        .store
        .mutate_sso_provider(
            actor.id,
            credential,
            kind,
            &name,
            SsoProviderMutation::Delete(&expected),
            context.as_context(),
        )
        .await
        .map_err(write_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

fn provider_kind(value: &str) -> Result<&'static str, Response> {
    match value.trim().to_ascii_lowercase().as_str() {
        "oidc" => Ok("oidc"),
        "saml" => Ok("saml"),
        _ => Err(api_error(
            StatusCode::BAD_REQUEST,
            "kind must be 'oidc' or 'saml'",
        )),
    }
}

fn valid_name(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 32
        && value
            .bytes()
            .all(|ch| ch.is_ascii_lowercase() || ch.is_ascii_digit() || matches!(ch, b'-' | b'_'))
}

fn require_database_provider(config: &Config, kind: &str, name: &str) -> Result<(), Response> {
    let environment = if kind == "oidc" {
        &config.oidc_providers
    } else {
        &config.saml_providers
    };
    if environment.iter().any(|configured| configured == name) {
        return Err(api_error(
            StatusCode::CONFLICT,
            "provider is defined by the deployment environment",
        ));
    }
    Ok(())
}

fn not_found() -> Response {
    api_error(StatusCode::NOT_FOUND, "SSO provider not found")
}

fn write_error(error: SsoProviderWriteError) -> Response {
    match error {
        SsoProviderWriteError::AdminRequired => admin_only(),
        SsoProviderWriteError::Changed => api_error(
            StatusCode::CONFLICT,
            "SSO provider changed, reload and retry",
        ),
        SsoProviderWriteError::Unavailable(error) => unavailable(error),
    }
}
