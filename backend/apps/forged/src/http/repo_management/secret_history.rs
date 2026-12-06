use axum::{
    Json, Router,
    extract::{Path, Query, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::get,
};
use forged_store::SecretHistoryError;
use serde::Deserialize;
use serde_json::json;

use super::{RepositoryState, identify, mutation_error, protections::AuditMetadata};
use crate::http::{api_error, private_response, write_auth};

pub(in crate::http) fn router(writes: bool) -> Router<RepositoryState> {
    let route = get(report);
    Router::new().route(
        "/api/repos/{owner}/{name}/secret-protection/scan",
        if writes { route.post(scan) } else { route },
    )
}

#[derive(Deserialize)]
struct PageQuery {
    after: Option<String>,
    generation: Option<String>,
}

async fn report(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<PageQuery>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, method) = identify(&state, &headers).await?;
    let repository = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let credential = method.account(&headers).ok_or_else(unauthorized)?;
    let generation = query
        .generation
        .as_deref()
        .filter(|value| !value.is_empty())
        .map(|value| value.parse::<i64>())
        .transpose()
        .map_err(|_| cursor_error())?;
    let after = query.after.unwrap_or_default();
    if !after.is_empty()
        && (generation.is_none()
            || !matches!(after.len(), 40 | 64)
            || !after.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        return Err(cursor_error());
    }
    let result = state
        .store
        .read_secret_history(
            &repository,
            &actor,
            credential,
            &after.to_ascii_lowercase(),
            generation,
        )
        .await
        .map_err(history_error)?;
    Ok(private_response(Json(result).into_response()))
}

#[derive(Deserialize)]
struct ScanQuery {
    background: Option<String>,
}

async fn scan(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    Query(query): Query<ScanQuery>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers();
    let (actor, method) = identify(&state, headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, headers).await?;
    let credential = method.account(headers).ok_or_else(unauthorized)?;
    let repository = state.lookup(&owner, &name, Some(actor.id), false).await?;
    let metadata = AuditMetadata::from_request(&request);
    let audit = metadata.for_actor(&actor);
    if query.background.as_deref() == Some("1") {
        let report = state
            .store
            .queue_secret_history(&repository, &audit, credential)
            .await
            .map_err(history_error)?;
        let status = if report.job.active() {
            StatusCode::ACCEPTED
        } else {
            StatusCode::OK
        };
        return Ok(private_response((status, Json(report)).into_response()));
    }

    let (repository, git) = state
        .open_authorized(repository, Some(actor.id), false)
        .await?;
    state
        .store
        .authorize_inline_secret_history(&repository, &actor, credential)
        .await
        .map_err(history_error)?;
    let scan = git.scan_current_secret_history().await.map_err(|error| {
        eprintln!("historical secret scan unavailable: {error:#}");
        api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "historical secret scan unavailable",
        )
    })?;
    let findings = crate::secret_history::redacted_findings(scan.findings);
    let credential = method.account(headers).ok_or_else(unauthorized)?;
    state
        .store
        .audit_inline_secret_history(
            &repository,
            &audit,
            credential,
            scan.complete,
            scan.reason,
            &findings,
        )
        .await
        .map_err(history_error)?;
    if scan.reason == Some("unavailable") {
        return Err(api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "historical secret scan unavailable",
        ));
    }
    Ok(private_response(
        Json(json!({"complete": scan.complete, "findings": findings})).into_response(),
    ))
}

fn cursor_error() -> Response {
    api_error(
        StatusCode::BAD_REQUEST,
        "a valid scan generation and object cursor are required",
    )
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "unauthorized")
}

fn history_error(error: SecretHistoryError) -> Response {
    match error {
        SecretHistoryError::Repository(error) => mutation_error(error),
        SecretHistoryError::Unauthorized => unauthorized(),
        SecretHistoryError::Changed => {
            api_error(StatusCode::CONFLICT, "historical secret scan has changed")
        }
        SecretHistoryError::InProgress => api_error(
            StatusCode::CONFLICT,
            "historical secret scan is still in progress",
        ),
        SecretHistoryError::Unavailable(error) => {
            eprintln!("historical secret scan unavailable: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "historical secret scan unavailable",
            )
        }
    }
}
