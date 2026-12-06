use axum::{
    Json, Router,
    extract::{Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use forged_store::{AdminSiteSettings, SiteSettingsChange, SiteSettingsPatch};
use serde::Deserialize;
use serde_json::json;

use super::{
    AccountState, admin_only, request::login_context, site_admin, unauthorized, unavailable,
};
use crate::http::{api_error, private_response, read_json, write_auth};

const BODY_LIMIT: usize = 16 * 1024;

#[derive(Deserialize)]
struct MaintenanceRequest {
    enabled: bool,
    #[serde(default)]
    message: String,
}

#[derive(Deserialize)]
struct TwoFactorRequest {
    require_2fa: bool,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new()
        .route(
            "/api/admin/site-settings",
            get(settings).patch(patch_settings),
        )
        .route(
            "/api/admin/maintenance",
            get(maintenance).post(set_maintenance),
        )
        .route("/api/admin/site/require-2fa", put(set_two_factor))
}

async fn settings(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let settings = state
        .store
        .admin_site_settings()
        .await
        .map_err(unavailable)?;
    Ok(private_response(Json(settings).into_response()))
}

async fn maintenance(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    site_admin(&state, &headers).await?;
    let settings = state
        .store
        .admin_site_settings()
        .await
        .map_err(unavailable)?;
    Ok(maintenance_response(settings))
}

async fn patch_settings(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let settings = change(&state, request, |mut patch: SiteSettingsPatch| {
        if let Some(name) = &mut patch.site_name {
            *name = name.trim().to_owned();
            reject_nul(name)?;
        }
        Ok(SiteSettingsChange::Patch(patch))
    })
    .await?;
    Ok(private_response(Json(settings).into_response()))
}

async fn set_maintenance(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let settings = change(&state, request, |input: MaintenanceRequest| {
        reject_nul(&input.message)?;
        Ok(SiteSettingsChange::Maintenance {
            enabled: input.enabled,
            message: input.message,
        })
    })
    .await?;
    Ok(maintenance_response(settings))
}

async fn set_two_factor(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    change(&state, request, |input: TwoFactorRequest| {
        Ok(SiteSettingsChange::RequireTwoFactor(input.require_2fa))
    })
    .await?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn change<T: serde::de::DeserializeOwned>(
    state: &AccountState,
    request: Request,
    input: impl FnOnce(T) -> Result<SiteSettingsChange, Response>,
) -> Result<AdminSiteSettings, Response> {
    let headers = request.headers().clone();
    let (actor, method) = site_admin(state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let context = login_context(state, &request);
    let input = input(read_json(request, BODY_LIMIT).await?)?;
    state
        .store
        .change_site_settings(actor.id, credential, input, context.as_context())
        .await
        .map_err(unavailable)?
        .ok_or_else(admin_only)
}

fn maintenance_response(settings: AdminSiteSettings) -> Response {
    private_response(
        Json(json!({
            "enabled": settings.maintenance,
            "message": settings.maintenance_msg,
        }))
        .into_response(),
    )
}

fn reject_nul(value: &str) -> Result<(), Response> {
    if value.contains('\0') {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid text field"));
    }
    Ok(())
}
