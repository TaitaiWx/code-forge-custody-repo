mod embeddings;
mod pipelines;
mod pull_requests;
mod repositories;
mod risk;

pub(super) use pull_requests::schedule_review;

use std::{convert::Infallible, time::Duration};

use axum::{
    Extension, Json, Router,
    extract::{Request, State},
    http::{HeaderMap, HeaderValue, StatusCode},
    response::{
        IntoResponse, Response,
        sse::{Event, KeepAlive, Sse},
    },
    routing::{get, post},
};
use forged_store::Identity;
use futures_util::stream;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;

use crate::ai::{Error, Prompt, Provider};

use super::{api_error, private_response, read_json, repository::RepositoryState, write_auth};

const BODY_LIMIT: usize = 1 << 20;
const CHAT_STREAM_TIMEOUT: Duration = Duration::from_secs(60);

pub(super) fn router() -> Router<RepositoryState> {
    Router::new()
        .route("/api/ai/status", get(status))
        .route("/api/ai/explain", post(explain))
        .route("/api/ai/explain/stream", post(explain_stream))
        .route("/api/ai/commit-msg", post(commit_message))
        .route("/api/ai/commit-msg/stream", post(commit_message_stream))
        .merge(repositories::router())
        .merge(pipelines::router())
        .merge(embeddings::router())
        .merge(pull_requests::router())
        .merge(risk::router())
}

#[derive(Default, Deserialize)]
struct ExplainRequest {
    #[serde(default)]
    language: String,
    #[serde(default)]
    code: String,
}

#[derive(Default, Deserialize)]
struct CommitRequest {
    #[serde(default)]
    diff: String,
}

async fn status(
    State(state): State<RepositoryState>,
    headers: HeaderMap,
) -> Result<Response, Response> {
    identify(&state, &headers).await?;
    let provider = state.ai.as_ref();
    Ok(private_response(
        Json(json!({
            "enabled": provider.is_some(),
            "model": provider.map_or("", Provider::model),
        }))
        .into_response(),
    ))
}

async fn explain(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    authorize_request(&state, request.headers()).await?;
    let provider = configured(&state)?;
    let prompt = explanation(read_json(request, BODY_LIMIT).await?)?;
    answer(provider, prompt, "explanation").await
}

async fn explain_stream(
    State(state): State<RepositoryState>,
    Extension(stop): Extension<CancellationToken>,
    request: Request,
) -> Result<Response, Response> {
    authorize_request(&state, request.headers()).await?;
    let provider = configured(&state)?;
    let prompt = explanation(read_json(request, BODY_LIMIT).await?)?;
    Ok(stream_answer(provider, prompt, stop, CHAT_STREAM_TIMEOUT, None).await)
}

async fn commit_message(
    State(state): State<RepositoryState>,
    request: Request,
) -> Result<Response, Response> {
    authorize_request(&state, request.headers()).await?;
    let provider = configured(&state)?;
    let input: CommitRequest = read_json(request, BODY_LIMIT).await?;
    answer(provider, conventional_commit(input.diff), "message").await
}

async fn commit_message_stream(
    State(state): State<RepositoryState>,
    Extension(stop): Extension<CancellationToken>,
    request: Request,
) -> Result<Response, Response> {
    authorize_request(&state, request.headers()).await?;
    let provider = configured(&state)?;
    let input: CommitRequest = read_json(request, BODY_LIMIT).await?;
    Ok(stream_answer(
        provider,
        conventional_commit(input.diff),
        stop,
        CHAT_STREAM_TIMEOUT,
        None,
    )
    .await)
}

fn explanation(input: ExplainRequest) -> Result<Prompt, Response> {
    if input.code.is_empty() {
        return Err(api_error(StatusCode::BAD_REQUEST, "code required"));
    }
    let language = truncate(&input.language, 120);
    Ok(Prompt {
        system: "Explain the code in at most 200 words for a developer new to the project. Cover behavior, key data structures, edge cases and obvious risks. Use Markdown.",
        user: format!(
            "Language: {language}\n\n```\n{}\n```",
            truncate(&input.code, 20_000)
        ),
        max_tokens: 800,
    })
}

fn conventional_commit(diff: String) -> Prompt {
    Prompt {
        system: "Write a Conventional Commits message for this diff. Use an imperative subject of at most 72 characters, followed by a blank line and 1–3 bullets explaining why. Output only the message, without a code block.",
        user: truncate(&diff, 8_000).to_string(),
        max_tokens: 400,
    }
}

async fn answer(provider: &Provider, prompt: Prompt, key: &str) -> Result<Response, Response> {
    let text = provider.chat(&prompt).await.map_err(provider_error)?;
    Ok(private_response(
        Json(json!({ (key): text, "model": provider.model()})).into_response(),
    ))
}

async fn stream_answer(
    provider: &Provider,
    prompt: Prompt,
    stop: CancellationToken,
    timeout: Duration,
    sources: Option<Value>,
) -> Response {
    let input = tokio::select! {
        biased;
        _ = stop.cancelled() => Err(Error::IncompleteStream),
        result = provider.stream(&prompt, timeout) => result,
    };
    let model = provider.model().to_owned();
    let body = stream::unfold(Some((input, stop, model, sources)), |state| async move {
        let (input, stop, model, sources) = state?;
        let result = match input {
            Ok(mut input) => {
                let next = tokio::select! {
                    biased;
                    _ = stop.cancelled() => Err(Error::IncompleteStream),
                    result = input.next() => result,
                };
                match next {
                    Ok(Some(text)) => {
                        let event = json_event(json!({"chunk": text}));
                        return Some((event, Some((Ok(input), stop, model, sources))));
                    }
                    result => result,
                }
            }
            Err(error) => Err(error),
        };
        let mut end = json!({"done": true, "model": model});
        if let Some(sources) = sources {
            end["sources"] = sources;
        }
        if let Err(error) = result {
            end["error"] = json!(error.to_string());
        }
        Some((json_event(end), None))
    });
    let mut response = private_response(
        Sse::new(body)
            .keep_alive(KeepAlive::default())
            .into_response(),
    );
    response
        .headers_mut()
        .insert("x-accel-buffering", HeaderValue::from_static("no"));
    response
}

fn json_event(payload: Value) -> Result<Event, Infallible> {
    Ok(Event::default().data(payload.to_string()))
}

async fn identify(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<(Identity, write_auth::Credential), Response> {
    write_auth::identify(&state.store, headers)
        .await?
        .ok_or_else(|| api_error(StatusCode::UNAUTHORIZED, "unauthorized"))
}

async fn authorize_request(
    state: &RepositoryState,
    headers: &HeaderMap,
) -> Result<Identity, Response> {
    let (actor, method) = identify(state, headers).await?;
    write_auth::require_mutation(&state.store, &actor, method, headers).await?;
    Ok(actor)
}

fn configured(state: &RepositoryState) -> Result<&Provider, Response> {
    state
        .ai
        .as_ref()
        .ok_or_else(|| api_error(StatusCode::SERVICE_UNAVAILABLE, "AI not configured"))
}

pub(super) fn provider_error(error: Error) -> Response {
    let status = if matches!(error, Error::Busy) {
        StatusCode::SERVICE_UNAVAILABLE
    } else {
        StatusCode::BAD_GATEWAY
    };
    private_response((status, Json(json!({"error": error.to_string()}))).into_response())
}

fn truncate(text: &str, bytes: usize) -> &str {
    let mut end = text.len().min(bytes);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

async fn optional_json<T: serde::de::DeserializeOwned + Default>(
    request: Request,
) -> Result<T, Response> {
    let bytes = axum::body::to_bytes(request.into_body(), 4096)
        .await
        .map_err(|_| api_error(StatusCode::PAYLOAD_TOO_LARGE, "request exceeds the limit"))?;
    if bytes.is_empty() {
        return Ok(T::default());
    }
    serde_json::from_slice(&bytes).map_err(|_| api_error(StatusCode::BAD_REQUEST, "invalid JSON"))
}

fn model_json<T: serde::de::DeserializeOwned>(reply: &str) -> Result<T, Response> {
    let reply = reply.trim();
    let json = reply.strip_prefix("```").and_then(|fenced| {
        let (language, body) = fenced.split_once('\n')?;
        (language.trim().is_empty() || language.trim().eq_ignore_ascii_case("json"))
            .then(|| body.strip_suffix("```"))
            .flatten()
    });
    serde_json::from_str(json.unwrap_or(reply)).map_err(|_| provider_error(Error::InvalidReply))
}
