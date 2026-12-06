use std::time::Duration;

use axum::{
    Json, Router,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
    routing::post,
};
use serde_json::json;

use super::{AccountState, site_admin};
use crate::{
    ai::Prompt,
    http::{api_error, private_response, write_auth},
};

pub(super) fn router() -> Router<AccountState> {
    Router::new().route("/api/admin/test-ai", post(check))
}

async fn check(
    State(state): State<AccountState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    let (actor, method) = site_admin(&state, &headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, &headers).await?;
    let provider = state.ai.as_ref().ok_or_else(|| {
        api_error(
            StatusCode::BAD_REQUEST,
            "AI provider not configured (set FORGED_AI_API_KEY)",
        )
    })?;
    let prompt = Prompt {
        system: "This is an AI provider connectivity check.",
        user: "Reply with the single word 'pong'.".into(),
        max_tokens: 32,
    };
    let reply = provider
        .chat_with_timeout(&prompt, Duration::from_secs(15))
        .await
        .map_err(super::super::ai::provider_error)?;
    Ok(private_response(
        Json(json!({"ok": true, "reply": reply, "model": provider.model()})).into_response(),
    ))
}
