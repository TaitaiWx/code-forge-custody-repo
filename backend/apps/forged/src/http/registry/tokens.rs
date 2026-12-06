use std::net::SocketAddr;

use axum::{
    Json, Router,
    extract::{ConnectInfo, Path, Request, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
    routing::{delete, get},
};
use forged_store::{LoginContext, RegistryScope};
use serde::Deserialize;
use serde_json::json;

use super::{
    super::{api_error, private_response, read_json, write_auth},
    RepositoryState,
    catalog::api_registry_error,
};

pub(super) fn router(account_writes: bool) -> Router<RepositoryState> {
    let list_route = get(list);
    if account_writes {
        Router::new()
            .route("/api/registry/tokens", list_route.post(create))
            .route("/api/registry/tokens/{id}", delete(revoke))
    } else {
        Router::new().route("/api/registry/tokens", list_route)
    }
}

async fn list(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, _) = write_auth::identify(&state.store, &headers)
        .await?
        .ok_or_else(unauthorized)?;
    let tokens = state
        .store
        .registry_tokens(actor.id)
        .await
        .map_err(|error| api_registry_error(error.into()))?;
    Ok(private_response(Json(tokens).into_response()))
}

#[derive(Deserialize)]
struct CreateRequest {
    #[serde(default)]
    name: String,
    #[serde(default)]
    scope: String,
}

async fn create(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let audit = AuditRequest::from(&request);
    let (actor, method) = write_auth::identify(&state.store, &headers)
        .await?
        .ok_or_else(unauthorized)?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let issuer = method.account(&headers).ok_or_else(unauthorized)?;
    let input: CreateRequest = read_json(request, 8192).await?;
    let name = input.name.trim();
    if name.len() > 128 || name.chars().any(char::is_control) || input.scope.len() > 256 {
        return Err(api_error(
            StatusCode::BAD_REQUEST,
            "invalid registry token settings",
        ));
    }
    let scope = RegistryScope::parse(&input.scope)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid registry token scope"))?;
    let (metadata, token) = state
        .store
        .create_registry_token(
            &actor,
            issuer,
            if name.is_empty() { "default" } else { name },
            scope,
            audit.context(),
        )
        .await
        .map_err(|error| api_registry_error(error.into()))?
        .ok_or_else(unauthorized)?;
    Ok(private_response((StatusCode::CREATED, Json(json!({
        "id": metadata.id, "name": metadata.name, "scope": metadata.scope, "token": token,
        "hint": "Save this token now. Use it as an npm auth token or as the password when logging in to the registry."
    }))).into_response()))
}

async fn revoke(
    State(state): State<RepositoryState>,
    Path(id): Path<String>,
    request: Request,
) -> Result<Response, Response> {
    let id = id
        .parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| api_error(StatusCode::BAD_REQUEST, "invalid registry token ID"))?;
    let headers = request.headers();
    let (actor, method) = write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(unauthorized)?;
    write_auth::require_mutation(&state.store, &actor, method, headers).await?;
    let issuer = method.account(headers).ok_or_else(unauthorized)?;
    let removed = state
        .store
        .delete_registry_token(&actor, issuer, id, AuditRequest::from(&request).context())
        .await
        .map_err(|error| api_registry_error(error.into()))?;
    if !removed {
        return Err(api_error(StatusCode::NOT_FOUND, "registry token not found"));
    }
    Ok(private_response(StatusCode::NO_CONTENT.into_response()))
}

struct AuditRequest {
    ip: String,
    user_agent: String,
}

impl AuditRequest {
    fn from(request: &Request) -> Self {
        let ip = request
            .extensions()
            .get::<ConnectInfo<SocketAddr>>()
            .map(|ConnectInfo(peer)| peer.ip().to_string())
            .unwrap_or_default();
        let user_agent = request
            .headers()
            .get(header::USER_AGENT)
            .and_then(|value| value.to_str().ok())
            .unwrap_or_default()
            .chars()
            .take(1024)
            .collect();
        Self { ip, user_agent }
    }

    fn context(&self) -> LoginContext<'_> {
        LoginContext {
            ip: &self.ip,
            user_agent: &self.user_agent,
        }
    }
}

fn unauthorized() -> Response {
    api_error(StatusCode::UNAUTHORIZED, "unauthorized")
}
