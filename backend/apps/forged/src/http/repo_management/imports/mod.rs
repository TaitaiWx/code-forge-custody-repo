use axum::{
    Json, Router,
    extract::{Path, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{get, post},
};
use forged_store::{ImportAdmission, RepositoryCreationError, RepositoryImport};
use serde::{Deserialize, Serialize};
use url::Url;
use zeroize::Zeroizing;

use super::{RepositoryState, identify, unavailable};
use crate::http::{api_error, private_response, read_json, write_auth};

mod github;
mod transport;
mod worker;
pub(crate) use worker::recover_batch_leases;

const BODY_LIMIT: usize = 32 * 1024;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/import", post(start))
        .route("/api/import/{id}", get(status))
        .route("/api/imports", get(list))
        .route("/api/imports/{id}", get(status))
        .route("/api/import-from-github", post(github::start))
        .route(
            "/api/repos/{owner}/{name}/import/github-history",
            post(github::history),
        )
}

#[derive(Deserialize)]
struct ImportRequest {
    url: Option<String>,
    name: Option<String>,
    token: Option<String>,
}

async fn start(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    let (context, request) = worker::ImportContext::authorize(&state, request).await?;
    let input: ImportRequest = read_json(request, BODY_LIMIT).await?;
    let raw_url = input.url.as_deref().unwrap_or_default();
    if raw_url.is_empty() {
        return Err(api_error(StatusCode::BAD_REQUEST, "url required"));
    }
    let source = parse_url(raw_url).ok_or_else(|| {
        api_error(
            StatusCode::BAD_REQUEST,
            "use an HTTP or HTTPS Git URL without credentials, a query, or a fragment",
        )
    })?;
    let token = checked_token(input.token, source.scheme() == "https")?;
    let name = input.name.unwrap_or_default().trim().to_owned();
    let name = if name.is_empty() {
        suggested_name(&source)
    } else {
        name
    };
    if !valid_name(&name) {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid name (could not infer; pass name)",
        ));
    }
    let preview = context.preview(&state.store, "").await?;
    let mut admissions = worker::enqueue(
        state,
        context,
        preview.destination,
        vec![worker::Source { name, url: source }],
        token,
    )
    .await?;
    let id = match admissions.pop() {
        Some(ImportAdmission::Accepted(id)) => id,
        Some(ImportAdmission::Exists) => {
            return Err(creation_error(RepositoryCreationError::NameTaken));
        }
        Some(ImportAdmission::InProgress) => {
            return Err(api_error(
                StatusCode::CONFLICT,
                "an import for this destination is already active",
            ));
        }
        None => return Err(import_unavailable()),
    };
    Ok(private_response(
        (
            StatusCode::ACCEPTED,
            Json(serde_json::json!({ "import_id": id })),
        )
            .into_response(),
    ))
}

fn checked_token(raw: Option<String>, https: bool) -> Result<Option<Zeroizing<String>>, Response> {
    let token = raw.filter(|token| !token.is_empty()).map(Zeroizing::new);
    if let Some(token) = &token
        && (!https || token.len() > 8192 || !token.bytes().all(|byte| byte.is_ascii_graphic()))
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "a valid import token requires HTTPS",
        ));
    }
    Ok(token)
}

#[derive(Serialize)]
struct ImportResponse {
    id: i64,
    url: String,
    status: String,
    error: String,
    created_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    finished_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_repo_id: Option<i64>,
}

impl ImportResponse {
    fn new(record: RepositoryImport, detail: bool) -> Self {
        let url = Url::parse(&record.source_url)
            .ok()
            .and_then(|mut url| {
                url.set_username("").ok()?;
                url.set_password(None).ok()?;
                url.set_query(None);
                url.set_fragment(None);
                Some(url.into())
            })
            .unwrap_or_default();
        Self {
            id: record.id,
            url,
            status: record.status,
            error: record.error,
            created_at: record.created_at,
            finished_at: detail.then_some(record.finished_at).flatten(),
            target_repo_id: record.target_repo,
        }
    }
}

async fn status(
    State(state): State<RepositoryState>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let id = id
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    let record = state
        .store
        .repository_import(id)
        .await
        .map_err(unavailable)?
        .ok_or_else(|| api_error(StatusCode::NOT_FOUND, "import not found"))?;
    if record.user_id != actor.id && !actor.is_admin {
        return Err(api_error(StatusCode::FORBIDDEN, "not yours"));
    }
    Ok(private_response(
        Json(ImportResponse::new(record, true)).into_response(),
    ))
}

async fn list(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = identify(&state, &headers).await?;
    let records: Vec<_> = state
        .store
        .repository_imports(actor.id)
        .await
        .map_err(unavailable)?
        .into_iter()
        .map(|record| ImportResponse::new(record, false))
        .collect();
    Ok(private_response(Json(records).into_response()))
}

fn parse_url(raw: &str) -> Option<Url> {
    if raw.len() > 4096
        || raw
            .chars()
            .any(|character| character.is_whitespace() || character.is_control())
        || raw.contains('\\')
    {
        return None;
    }
    let url = Url::parse(raw).ok()?;
    (matches!(url.scheme(), "http" | "https")
        && url.has_host()
        && url.username().is_empty()
        && url.password().is_none()
        && url.query().is_none()
        && url.fragment().is_none())
    .then_some(url)
}

fn suggested_name(source: &Url) -> String {
    let Some(segment) = source
        .path_segments()
        .and_then(|segments| segments.rev().find(|s| !s.is_empty()))
    else {
        return String::new();
    };
    let Ok(decoded) = percent_encoding::percent_decode_str(segment).decode_utf8() else {
        return String::new();
    };
    decoded.strip_suffix(".git").unwrap_or(&decoded).into()
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !matches!(name, "." | "..")
        && !name.to_ascii_lowercase().ends_with(".wiki")
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
}

fn creation_error(error: RepositoryCreationError) -> Response {
    match error {
        RepositoryCreationError::Unauthorized => api_error(
            StatusCode::UNAUTHORIZED,
            "authorization changed; retry the request",
        ),
        RepositoryCreationError::NameTaken => api_error(
            StatusCode::CONFLICT,
            "you already have a repo with that name",
        ),
        RepositoryCreationError::Maintenance => api_error(
            StatusCode::SERVICE_UNAVAILABLE,
            "Forge is in maintenance mode",
        ),
        RepositoryCreationError::InvalidNamespace => api_error(
            StatusCode::BAD_REQUEST,
            "unknown or changed import destination namespace",
        ),
        RepositoryCreationError::OrganizationAccess
        | RepositoryCreationError::OrganizationCreationDisabled
        | RepositoryCreationError::OrganizationPrivateOnly => api_error(
            StatusCode::FORBIDDEN,
            "you cannot import repositories into this namespace",
        ),
        RepositoryCreationError::Unavailable(error) => unavailable(error),
    }
}

fn import_unavailable() -> Response {
    api_error(
        StatusCode::SERVICE_UNAVAILABLE,
        "repository import unavailable",
    )
}
