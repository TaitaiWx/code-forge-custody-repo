use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::post,
};
use serde::Deserialize;
use serde_json::json;

use crate::mail::Mailer;

use super::super::{api_error, private_response};
use super::{AccountState, authorize_write};

const BODY_LIMIT: usize = 16 * 1024;
const TEST_SUBJECT: &str = "[forged] SMTP test";
const TEST_BODY: &str = "This is a test email from forged. If you received it, SMTP is configured correctly.\n\n-- forged";

#[derive(Default, Deserialize)]
struct TestSmtpRequest {
    to: Option<String>,
}

pub(super) fn router() -> Router<AccountState> {
    Router::new().route("/api/admin/test-smtp", post(test_smtp))
}

async fn test_smtp(
    State(state): State<AccountState>,
    request: Request,
) -> Result<Response, Response> {
    let headers = request.headers().clone();
    let actor = authorize_write(&state, &headers).await?;
    if !actor.is_admin {
        return Err(api_error(StatusCode::FORBIDDEN, "site admin only"));
    }
    let Some(mailer) = &state.mailer else {
        return Err(if Mailer::configured(&state.config) {
            api_error(StatusCode::SERVICE_UNAVAILABLE, "SMTP unavailable")
        } else {
            api_error(
                StatusCode::BAD_REQUEST,
                "SMTP not configured (set FORGED_SMTP_HOST etc.)",
            )
        });
    };

    let invalid_json = || api_error(StatusCode::BAD_REQUEST, "invalid JSON");
    let body = to_bytes(request.into_body(), BODY_LIMIT)
        .await
        .map_err(|_| invalid_json())?;
    let input = if body.iter().all(u8::is_ascii_whitespace) {
        TestSmtpRequest::default()
    } else {
        serde_json::from_slice::<Option<TestSmtpRequest>>(&body)
            .map_err(|_| invalid_json())?
            .unwrap_or_default()
    };

    let send_failed = || api_error(StatusCode::BAD_GATEWAY, "SMTP delivery failed");
    let requested = input.to.as_deref().unwrap_or_default();
    if requested.contains(char::is_control) {
        return Err(send_failed());
    }
    let to = requested.trim();
    let actor = authorize_write(&state, &headers).await?;
    if !actor.is_admin {
        return Err(api_error(StatusCode::FORBIDDEN, "site admin only"));
    }
    let to = if to.is_empty() { &actor.email } else { to };
    mailer
        .send(to, TEST_SUBJECT, TEST_BODY)
        .await
        .map_err(|_| send_failed())?;
    Ok(private_response(
        Json(json!({ "sent": true, "to": to })).into_response(),
    ))
}
