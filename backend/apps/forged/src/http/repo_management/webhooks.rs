use axum::{
    Json, Router,
    extract::{Path, RawQuery, Request, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use forged_store::{
    AccountCredential, Identity, NewRepositoryWebhook, PipelineControlError, ReadableRepository,
    WebhookManagementError,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{RepositoryState, identify, mutation_error, protections::AuditMetadata, require_admin};
use crate::http::{api_error, private_response, read_json, write_auth};

const BODY_LIMIT: usize = 25 << 20;

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/repos/{owner}/{name}/webhooks", get(list).post(create))
        .route("/api/repos/{owner}/{name}/webhooks/{id}", delete(remove))
        .route("/api/repos/{owner}/{name}/hooks", get(list).post(create))
        .route("/api/repos/{owner}/{name}/hooks/{id}", delete(remove))
        .route(
            "/api/repos/{owner}/{name}/webhooks/{id}/deliveries",
            get(deliveries),
        )
}

async fn list(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor, credential) = authorize(&state, &headers, &owner, &name, false).await?;
    let hooks = state
        .store
        .repository_webhooks(&repo, &actor, credential)
        .await
        .map_err(webhook_error)?;
    Ok(private_response(Json(hooks).into_response()))
}

async fn deliveries(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    RawQuery(query): RawQuery,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (repo, actor, credential) = authorize(&state, &headers, &owner, &name, false).await?;
    let hook = id
        .parse::<i64>()
        .ok()
        .filter(|id| *id != 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "bad webhook id"))?;
    let limit = url::form_urlencoded::parse(query.as_deref().unwrap_or_default().as_bytes())
        .find(|(key, _)| key == "limit")
        .and_then(|(_, value)| value.parse().ok())
        .unwrap_or_default();
    let history = state
        .store
        .repository_webhook_deliveries(&repo, &actor, credential, hook, limit)
        .await
        .map_err(|error| match error {
            WebhookManagementError::Repository(PipelineControlError::Forbidden) => {
                api_error(StatusCode::FORBIDDEN, "forbidden")
            }
            error => webhook_error(error),
        })?;
    Ok(private_response(Json(history).into_response()))
}

#[derive(Default, Deserialize)]
struct CreateWebhook {
    url: Option<String>,
    secret: Option<String>,
    #[serde(default)]
    events: Value,
    transformer: Option<String>,
}

async fn create(
    State(state): State<RepositoryState>,
    Path((owner, name)): Path<(String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let (repo, actor, credential) = authorize(&state, &headers, &owner, &name, true).await?;
    let audit = AuditMetadata::from_request(&request);
    let input = read_json::<Option<CreateWebhook>>(request, BODY_LIMIT)
        .await?
        .unwrap_or_default();
    let destination = input
        .url
        .as_deref()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "url required"))?;
    if destination.chars().any(char::is_control)
        || !url::Url::parse(destination)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
    {
        return Err(api_error(StatusCode::BAD_REQUEST, "invalid webhook URL"));
    }
    let secret = input.secret.as_deref().unwrap_or_default();
    let transformer = input.transformer.as_deref().unwrap_or_default();
    let events = subscription_string(&input.events);
    if [secret, transformer, &events]
        .iter()
        .any(|value| value.contains('\0'))
    {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid webhook configuration",
        ));
    }
    let id = state
        .store
        .create_repository_webhook(
            &repo,
            &audit.for_actor(&actor),
            credential,
            NewRepositoryWebhook {
                url: destination,
                secret,
                events: &events,
                transformer,
            },
        )
        .await
        .map_err(webhook_error)?;
    Ok(private_response(
        (StatusCode::CREATED, Json(json!({"id": id}))).into_response(),
    ))
}

fn subscription_string(input: &Value) -> String {
    match input {
        Value::String(events) => events.clone(),
        Value::Array(events) => events
            .iter()
            .map(|event| {
                if event.is_null() {
                    Some("")
                } else {
                    event.as_str()
                }
            })
            .collect::<Option<Vec<_>>>()
            .map(|events| events.join(","))
            .unwrap_or_default(),
        _ => String::new(),
    }
}

async fn remove(
    State(state): State<RepositoryState>,
    Path((owner, name, id)): Path<(String, String, String)>,
    request: Request,
) -> Result<Response, Response> {
    let (repo, actor, credential) =
        authorize(&state, request.headers(), &owner, &name, true).await?;
    let audit = AuditMetadata::from_request(&request);
    let id = id
        .parse()
        .map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid id"))?;
    state
        .store
        .delete_repository_webhook(&repo, &audit.for_actor(&actor), credential, id)
        .await
        .map_err(webhook_error)?;
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

async fn authorize<'a>(
    state: &RepositoryState,
    headers: &'a HeaderMap,
    owner: &str,
    name: &str,
    write: bool,
) -> Result<(ReadableRepository, Identity, AccountCredential<'a>), Response> {
    let (actor, auth) = identify(state, headers).await?;
    if write {
        write_auth::require_mutation(&state.store, &actor, auth, headers).await?;
    }
    let repo = state.lookup(owner, name, Some(actor.id), false).await?;
    if write {
        require_admin(state, repo.id, actor.id).await?;
    }
    let credential = auth
        .account(headers)
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))?;
    Ok((repo, actor, credential))
}

fn webhook_error(error: WebhookManagementError) -> Response {
    match error {
        WebhookManagementError::NotFound => api_error(StatusCode::NOT_FOUND, "not found"),
        WebhookManagementError::Unauthorized => api_error(StatusCode::UNAUTHORIZED, "unauthorized"),
        WebhookManagementError::Repository(error) => mutation_error(error),
    }
}
