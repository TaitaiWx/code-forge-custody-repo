use std::time::Duration;

use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
    routing::{get, put},
};
use forged_store::{
    AccountCredential, CiRequestContext, CiWorkspaceLimits, Identity, OrganizationResourceError,
    OrganizationResourceRead, OrganizationResourceUpdate, OrganizationUsageHistory, Store,
};
use jiff::{Span, Timestamp, civil::Date};
use serde::Deserialize;
use tokio_util::sync::CancellationToken;

use super::{api_error, private_response, read_json, repository::RepositoryState, write_auth};

const CAPACITY_PATH: &str = "/api/orgs/{name}/ci-capacity";
const STORAGE_PATH: &str = "/api/orgs/{name}/storage";
const MONTHLY_USAGE_PATH: &str = "/api/orgs/{name}/usage/monthly/{month}";
const CI_ROOT_ONLY: &str = "CI capacity is available on the top-level organization";
const STORAGE_READ_ROOT_ONLY: &str = "storage usage is available on the top-level organization";
const STORAGE_EDIT_ROOT_ONLY: &str = "storage quota is available on the top-level organization";
const USAGE_ROOT_ONLY: &str = "usage history is available on the top-level organization";
const BODY_LIMIT: usize = 64 * 1024;

pub(super) fn router(writes: bool) -> Router<RepositoryState> {
    let mut routes = Router::new()
        .route(CAPACITY_PATH, get(ci_capacity))
        .route(STORAGE_PATH, get(storage_usage))
        .route("/api/orgs/{name}/usage", get(usage_history))
        .route(MONTHLY_USAGE_PATH, get(monthly_usage));
    if writes {
        routes = routes
            .route(CAPACITY_PATH, put(update_ci_capacity))
            .route(STORAGE_PATH, put(update_storage_quota))
            .route(MONTHLY_USAGE_PATH, put(finalize_monthly_usage));
    }
    routes
}

async fn ci_capacity(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let read = authorize_read(&state.store, &name, &headers).await?;
    let capacity = read.ci_capacity().await.map_err(|error| {
        resource_error(
            error,
            CI_ROOT_ONLY,
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not read CI capacity",
        )
    })?;
    Ok(private_response(Json(capacity).into_response()))
}

async fn storage_usage(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let read = authorize_read(&state.store, &name, &headers).await?;
    let usage = read.storage_usage().await.map_err(|error| {
        resource_error(
            error,
            STORAGE_READ_ROOT_ONLY,
            StatusCode::SERVICE_UNAVAILABLE,
            "could not read storage usage",
        )
    })?;
    Ok(private_response(Json(usage).into_response()))
}

async fn usage_history(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, Response> {
    let read = authorize_read(&state.store, &name, &headers).await?;
    if !read.is_root {
        return Err(api_error(StatusCode::NOT_FOUND, USAGE_ROOT_ONLY));
    }
    let params = url::form_urlencoded::parse(uri.query().unwrap_or_default().as_bytes());
    let param = |name: &str| {
        params
            .clone()
            .find_map(|(key, value)| (key == name).then_some(value))
    };
    let format = param("format");
    if !matches!(format.as_deref(), None | Some("" | "json" | "csv")) {
        return Err(bad_request("format must be json or csv"));
    }
    let tomorrow = jiff::tz::Offset::UTC.to_datetime(Timestamp::now()).date() + Span::new().days(1);
    let until = usage_date(param("until").as_deref(), tomorrow)
        .filter(|date| *date <= tomorrow)
        .ok_or_else(|| bad_request("until must be a UTC date at or before tomorrow"))?;
    let from = usage_date(param("from").as_deref(), until - Span::new().days(30))
        .ok_or_else(|| bad_request("from must be a UTC date in YYYY-MM-DD format"))?;

    let unavailable = || {
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "could not read organization usage history",
        )
    };
    let result = tokio::time::timeout(Duration::from_secs(10), read.usage_history(from, until))
        .await
        .map_err(|_| unavailable())?;
    let report = result.map_err(|error| {
        resource_error(
            error,
            "organization not found",
            StatusCode::SERVICE_UNAVAILABLE,
            "could not read organization usage history",
        )
    })?;
    if format.as_deref() == Some("csv") {
        Ok(usage_csv(report))
    } else {
        Ok(private_response(Json(report).into_response()))
    }
}

async fn monthly_usage(
    State(state): State<RepositoryState>,
    Path((name, month)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let read = authorize_read(&state.store, &name, &headers).await?;
    let from = usage_month(&month)?;
    let report = read
        .monthly_usage(from)
        .await
        .map_err(monthly_usage_error)?;
    Ok(private_response(Json(report).into_response()))
}

async fn finalize_monthly_usage(
    State(state): State<RepositoryState>,
    Path((name, month)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers();
    let (actor, method) = identify(&state.store, headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, headers).await?;
    if !actor.is_admin {
        return Err(site_admin_only());
    }
    let credential = method.account(headers).ok_or_else(unauthorized)?;
    let from = usage_month(&month)?;
    let ip = write_auth::BrowserTransport::peer(&request)
        .map(|peer| peer.to_string())
        .unwrap_or_default();
    let context = CiRequestContext {
        actor: &actor,
        ip: &ip,
        user_agent: headers
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default(),
    };
    let org_id = state
        .store
        .organization_resource_id(&name)
        .await
        .map_err(|error| monthly_usage_error(error.into()))?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "org not found"))?;
    let report = state
        .store
        .finalize_monthly_usage(org_id, from, credential, &context)
        .await
        .map_err(monthly_usage_error)?;
    Ok(private_response(Json(report).into_response()))
}

fn usage_month(input: &str) -> Result<Date, Response> {
    if input.len() == 7
        && let Ok(date) = format!("{input}-01").parse::<Date>()
        && date.strftime("%Y-%m").to_string() == input
        && date <= jiff::tz::Offset::UTC.to_datetime(Timestamp::now()).date()
    {
        return Ok(date);
    }
    Err(bad_request(
        "month must be a UTC calendar month in YYYY-MM format at or before the current month",
    ))
}

fn monthly_usage_error(error: OrganizationResourceError) -> Response {
    resource_error(
        error,
        USAGE_ROOT_ONLY,
        StatusCode::SERVICE_UNAVAILABLE,
        "could not process monthly organization usage",
    )
}

#[derive(Default, Deserialize)]
struct CiCapacityBody {
    pipeline_limit: Option<i64>,
    runner_job_limit: Option<i64>,
}

async fn update_ci_capacity(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    request: Request,
) -> Result<StatusCode, Response> {
    update_resources(state.store, &name, request, true).await
}

#[derive(Deserialize)]
struct StorageQuotaBody {
    quota_bytes: Option<i64>,
}

async fn update_storage_quota(
    State(state): State<RepositoryState>,
    Path(name): Path<String>,
    request: Request,
) -> Result<StatusCode, Response> {
    update_resources(state.store, &name, request, false).await
}

async fn update_resources(
    store: Store,
    name: &str,
    request: Request,
    edit_capacity: bool,
) -> Result<StatusCode, Response> {
    let (actor, method) = identify(&store, request.headers()).await?;
    write_auth::require_mutation(&store, &actor, method, request.headers()).await?;
    if !actor.is_admin {
        return Err(site_admin_only());
    }
    let missing_org = || api_error(StatusCode::NOT_FOUND, "org not found");
    let org_id = store
        .organization_resource_id(name)
        .await
        .map_err(|error| {
            eprintln!("could not look up organization resource scope: {error:#}");
            missing_org()
        })?
        .ok_or_else(missing_org)?;
    let ip = write_auth::BrowserTransport::peer(&request)
        .map(|peer| peer.to_string())
        .unwrap_or_default();
    let headers = request.headers().clone();
    let credential: AccountCredential<'_> = method.account(&headers).ok_or_else(unauthorized)?;
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default();
    let context = CiRequestContext {
        actor: &actor,
        ip: &ip,
        user_agent,
    };
    let (update, missing, status, message) = if edit_capacity {
        let input: Option<CiCapacityBody> = read_json(request, BODY_LIMIT)
            .await
            .map_err(|_| bad_request("invalid CI limits"))?;
        let input = input.unwrap_or_default();
        (
            OrganizationResourceUpdate::CiCapacity(CiWorkspaceLimits {
                pipeline_limit: input.pipeline_limit.unwrap_or_default(),
                runner_job_limit: input.runner_job_limit.unwrap_or_default(),
            }),
            CI_ROOT_ONLY,
            StatusCode::INTERNAL_SERVER_ERROR,
            "could not update CI capacity",
        )
    } else {
        let invalid = || bad_request("quota_bytes is required");
        let input: StorageQuotaBody = read_json(request, BODY_LIMIT)
            .await
            .map_err(|_| invalid())?;
        let quota = input.quota_bytes.ok_or_else(invalid)?;
        (
            OrganizationResourceUpdate::StorageQuota(quota),
            STORAGE_EDIT_ROOT_ONLY,
            StatusCode::SERVICE_UNAVAILABLE,
            "could not update storage quota",
        )
    };
    store
        .update_organization_resources(org_id, update, credential, &context)
        .await
        .map_err(|error| resource_error(error, missing, status, message))?;
    Ok(StatusCode::NO_CONTENT)
}

async fn authorize_read(
    store: &Store,
    name: &str,
    headers: &HeaderMap,
) -> Result<OrganizationResourceRead, Response> {
    let (actor, method) = identify(store, headers).await?;
    let credential = method.account(headers).ok_or_else(unauthorized)?;
    store
        .begin_organization_resource_read(name, actor.id, credential)
        .await
        .map_err(|error| {
            if matches!(error, OrganizationResourceError::Forbidden) {
                api_error(StatusCode::FORBIDDEN, "org admin or site admin required")
            } else {
                resource_error(
                    error,
                    "org not found",
                    StatusCode::SERVICE_UNAVAILABLE,
                    "could not authorize organization resource read",
                )
            }
        })
}

async fn identify(
    store: &Store,
    headers: &HeaderMap,
) -> Result<(Identity, write_auth::Credential), Response> {
    write_auth::identify(store, headers)
        .await?
        .ok_or_else(unauthorized)
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "unauthorized")
}

fn site_admin_only() -> Response {
    api_error(StatusCode::FORBIDDEN, "site admin only")
}

fn bad_request(message: &'static str) -> Response {
    api_error(StatusCode::BAD_REQUEST, message)
}

fn resource_error(
    error: OrganizationResourceError,
    missing: &'static str,
    error_status: StatusCode,
    error_message: &'static str,
) -> Response {
    match error {
        OrganizationResourceError::NotFound => api_error(StatusCode::NOT_FOUND, missing),
        OrganizationResourceError::Unauthorized => unauthorized(),
        OrganizationResourceError::Forbidden => site_admin_only(),
        OrganizationResourceError::InvalidLimits => bad_request(
            "pipeline_limit must be between 1 and 1024 and runner_job_limit between 1 and 4096",
        ),
        OrganizationResourceError::InvalidQuota => {
            bad_request("quota_bytes must be a nonnegative integer up to 9007199254740991")
        }
        OrganizationResourceError::InvalidRange => {
            bad_request("usage date range must span 1 to 366 UTC days")
        }
        OrganizationResourceError::StatementUnavailable => api_error(
            StatusCode::CONFLICT,
            "month must be closed, have recorded usage and no unfinished CI attempts",
        ),
        OrganizationResourceError::Database(error) => {
            eprintln!("{error_message}: {error:#}");
            api_error(error_status, error_message)
        }
    }
}

fn usage_date(value: Option<&str>, fallback: Date) -> Option<Date> {
    let Some(value) = value.filter(|value| !value.is_empty()) else {
        return Some(fallback);
    };
    let date = value.parse::<Date>().ok()?;
    (value.len() == 10 && date.to_string() == value).then_some(date)
}

fn usage_csv(report: OrganizationUsageHistory) -> Response {
    let mut csv = String::from(concat!(
        "org_id,date_utc,storage_observed_at,used_bytes,quota_bytes,git_bytes,lfs_bytes,",
        "release_bytes,artifact_bytes,cache_bytes,package_bytes,reserved_bytes,ci_attempts_started,",
        "ci_attempts_finished,ci_interrupted_attempts,ci_local_run_ms,ci_runner_run_ms,tracked_since\n"
    ));
    for day in report.days {
        let mut row: [String; 18] = Default::default();
        row[0] = report.org_id.to_string();
        row[1] = day.date.to_string();
        if let Some(storage) = day.storage {
            let usage = storage.usage;
            row[2] = storage.observed_at;
            row[3..12].clone_from_slice(&[
                usage.used_bytes.to_string(),
                usage.quota_bytes.to_string(),
                usage.git_bytes.to_string(),
                usage.lfs_bytes.to_string(),
                usage.release_bytes.to_string(),
                usage.artifact_bytes.to_string(),
                usage.cache_bytes.to_string(),
                usage.package_bytes.to_string(),
                usage.reserved_bytes.to_string(),
            ]);
        }
        if let Some(ci) = day.ci {
            row[12..17].clone_from_slice(&[
                ci.attempts_started.to_string(),
                ci.attempts_finished.to_string(),
                ci.interrupted_attempts.to_string(),
                ci.local_run_ms.to_string(),
                ci.runner_run_ms.to_string(),
            ]);
        }
        row[17].clone_from(&report.tracked_since);
        csv.push_str(&row.join(","));
        csv.push('\n');
    }
    private_response(
        (
            [
                (header::CONTENT_TYPE, "text/csv; charset=utf-8"),
                (
                    header::CONTENT_DISPOSITION,
                    "attachment; filename=\"forged-organization-usage.csv\"",
                ),
            ],
            csv,
        )
            .into_response(),
    )
}

pub(crate) async fn run_usage_maintenance(store: Store, stop: CancellationToken) {
    let mut tick = tokio::time::interval(Duration::from_secs(3600));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            _ = tick.tick() => (),
        }
        let pass = async {
            if let Err(error) = store.record_organization_storage_samples().await {
                eprintln!("could not record organization storage samples: {error:#}");
            }
            if let Err(error) = store.prune_organization_usage(Timestamp::now()).await {
                eprintln!("could not prune organization usage: {error:#}");
            }
        };
        tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            result = tokio::time::timeout(Duration::from_secs(120), pass) => {
                if result.is_err() {
                    eprintln!("organization usage maintenance reached its time limit");
                }
            },
        }
    }
}
