mod tools;

use axum::{
    Extension, Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::{StatusCode, header},
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::{Value, json};

use super::{
    api_error, private_response,
    repository::RepositoryState,
    write_auth::{BrowserTransport, bearer_token, valid_request_origin},
};

const STREAMABLE: &str = "2025-06-18";
const STREAMABLE_MARCH: &str = "2025-03-26";
const LEGACY: &str = "2024-11-05";
const MAX_BODY: usize = 1024 * 1024;

pub(super) fn router(config: &crate::Config) -> Router<RepositoryState> {
    Router::new()
        .route("/api/mcp/v1", post(handle))
        .layer(Extension(BrowserTransport::new(config)))
}

#[derive(Deserialize)]
struct Call {
    name: String,
    #[serde(default)]
    arguments: Value,
}

enum RpcError {
    InvalidParams,
    ToolFailed(String),
}

async fn handle(
    State(state): State<RepositoryState>,
    Extension(transport): Extension<BrowserTransport>,
    request: Request,
) -> Result<Response, Response> {
    if !valid_request_origin(request.headers(), transport.configured_origin().as_ref()) {
        return Err(api_error(
            StatusCode::FORBIDDEN,
            "invalid MCP request origin",
        ));
    }
    let version = match request.headers().get("mcp-protocol-version") {
        None => LEGACY,
        Some(version) => match version.to_str() {
            Ok(STREAMABLE) => STREAMABLE,
            Ok(STREAMABLE_MARCH) => STREAMABLE_MARCH,
            Ok(LEGACY) => LEGACY,
            _ => {
                return Err(api_error(
                    StatusCode::BAD_REQUEST,
                    "unsupported MCP protocol version",
                ));
            }
        },
    };
    let legacy = version == LEGACY;
    let unauthorized = || api_error(StatusCode::UNAUTHORIZED, "personal access token required");
    let token = bearer_token(request.headers())
        .filter(|token| token.len() <= 256)
        .ok_or_else(unauthorized)?;
    let actor = state
        .store
        .identity_for_token(token)
        .await
        .map_err(|error| {
            eprintln!("MCP authentication unavailable: {error:#}");
            api_error(
                StatusCode::SERVICE_UNAVAILABLE,
                "MCP authentication unavailable",
            )
        })?
        .ok_or_else(unauthorized)?;
    let authorization = request
        .headers()
        .get(header::AUTHORIZATION)
        .cloned()
        .ok_or_else(unauthorized)?;

    let body = to_bytes(request.into_body(), MAX_BODY).await.map_err(|_| {
        api_error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "could not read bounded MCP request",
        )
    })?;
    let message: Value = match serde_json::from_slice(&body) {
        Ok(message) => message,
        Err(_) => return Ok(rpc_error(&Value::Null, -32700, "parse error")),
    };
    let id = message.get("id");
    let method = message.get("method").and_then(Value::as_str);
    if message.get("jsonrpc").and_then(Value::as_str) != Some("2.0")
        || method.is_none_or(str::is_empty)
        || id.is_some_and(|id| !matches!(id, Value::Null | Value::Number(_) | Value::String(_)))
    {
        return Ok(rpc_error(&Value::Null, -32600, "invalid request"));
    }
    let Some(id) = id else {
        return Ok(private_response(StatusCode::ACCEPTED.into_response()));
    };
    let result = match method.unwrap_or_default() {
        "initialize" => {
            let version = match message
                .pointer("/params/protocolVersion")
                .and_then(Value::as_str)
            {
                Some(known @ (STREAMABLE | STREAMABLE_MARCH | LEGACY)) => known,
                Some(_) => STREAMABLE,
                None => version,
            };
            json!({
                "protocolVersion": version,
                "capabilities": {"tools": {}},
                "serverInfo": {"name": "forged", "version": crate::VERSION},
            })
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools": tools::descriptions()}),
        "tools/call" => {
            let call = message
                .get("params")
                .cloned()
                .and_then(|params| serde_json::from_value::<Call>(params).ok());
            let Some(call) = call else {
                return Ok(rpc_error(id, -32602, "invalid tool parameters"));
            };
            match tools::call(&state, actor.id, authorization, call).await {
                Ok(text) => json!({"content": [{"type": "text", "text": text}]}),
                Err(RpcError::InvalidParams) => {
                    return Ok(rpc_error(id, -32602, "invalid tool parameters"));
                }
                Err(RpcError::ToolFailed(message)) if legacy => {
                    return Ok(rpc_error(id, -32000, &message));
                }
                Err(RpcError::ToolFailed(message)) => {
                    json!({"isError": true, "content": [{"type": "text", "text": message}]})
                }
            }
        }
        _ => return Ok(rpc_error(id, -32601, "method not found")),
    };
    Ok(private_response(
        Json(json!({"jsonrpc": "2.0", "id": id, "result": result})).into_response(),
    ))
}

fn rpc_error(id: &Value, code: i32, message: &str) -> Response {
    private_response(
        Json(json!({
            "jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message},
        }))
        .into_response(),
    )
}
