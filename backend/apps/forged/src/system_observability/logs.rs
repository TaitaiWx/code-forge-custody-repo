use std::{
    collections::VecDeque,
    fmt,
    sync::{Mutex, OnceLock},
    time::Instant,
};

use axum::{
    extract::{MatchedPath, Request},
    middleware::Next,
    response::Response,
};
use jiff::Timestamp;
use serde::Serialize;

const CAPACITY: usize = 500;

static LOGS: OnceLock<Mutex<LogBuffer>> = OnceLock::new();

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum Level {
    Info,
    Warn,
    Error,
}

#[derive(Clone, Serialize)]
pub(crate) struct LogLine {
    seq: u64,
    time: Timestamp,
    level: Level,
    msg: &'static str,
    attrs: String,
}

struct LogBuffer {
    seq: u64,
    entries: VecDeque<LogLine>,
}

fn buffer() -> &'static Mutex<LogBuffer> {
    LOGS.get_or_init(|| {
        Mutex::new(LogBuffer {
            seq: u64::try_from(Timestamp::now().as_microsecond()).unwrap_or_default(),
            entries: VecDeque::with_capacity(CAPACITY),
        })
    })
}

pub(crate) fn record(level: Level, msg: &'static str, attrs: fmt::Arguments<'_>) {
    let attrs = attrs
        .to_string()
        .chars()
        .filter(|character| !character.is_control())
        .take(1024)
        .collect();
    let mut buffer = buffer()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    buffer.seq += 1;
    let entry = LogLine {
        seq: buffer.seq,
        time: Timestamp::now(),
        level,
        msg,
        attrs,
    };
    if buffer.entries.len() == CAPACITY {
        buffer.entries.pop_front();
    }
    buffer.entries.push_back(entry);
}

pub(crate) fn recent(since: u64, limit: usize) -> Vec<LogLine> {
    let buffer = buffer()
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if since > 0 {
        return buffer
            .entries
            .iter()
            .filter(|entry| entry.seq > since)
            .cloned()
            .collect();
    }
    buffer
        .entries
        .iter()
        .skip(buffer.entries.len().saturating_sub(limit))
        .cloned()
        .collect()
}

pub(crate) async fn capture_http(request: Request, next: Next) -> Response {
    let trace_id = super::telemetry::request_trace_id(&request);
    let login = request.method() == axum::http::Method::POST
        && matches!(
            request.uri().path(),
            "/api/auth/login" | "/api/auth/login/totp"
        );
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(|path| path.as_str().to_owned());
    let method = request.method().as_str();
    let method = match method {
        "GET" => "GET",
        "HEAD" => "HEAD",
        "POST" => "POST",
        "PUT" => "PUT",
        "PATCH" => "PATCH",
        "DELETE" => "DELETE",
        "OPTIONS" => "OPTIONS",
        _ => "OTHER",
    };
    let start = Instant::now();
    let mut response = next.run(request).await;
    let status = response.status();
    let elapsed = start.elapsed();
    super::metrics::record_request(status, elapsed, login);
    let Some(route) = route else {
        return response;
    };
    if status.is_success()
        && (response.headers().contains_key("server-timing")
            || (method == "GET" && route == "/api/repos/{owner}/{name}"))
        && let Ok(duration) =
            format!("application;dur={:.2}", elapsed.as_secs_f64() * 1000.0).parse()
    {
        response.headers_mut().append("server-timing", duration);
    }
    if matches!(
        route.as_str(),
        "/api/health" | "/healthz" | "/livez" | "/readyz" | "/metrics" | "/api/admin/system/logs"
    ) || (status.is_success()
        && method == "GET"
        && matches!(
            route.as_str(),
            "/api/admin/system/stats" | "/api/admin/system/queues"
        ))
    {
        return response;
    }
    let level = if status.is_server_error() {
        Level::Error
    } else if status.is_client_error() {
        Level::Warn
    } else {
        Level::Info
    };
    let trace = trace_id
        .map(|id| format!(" trace_id={id}"))
        .unwrap_or_default();
    record(
        level,
        "http",
        format_args!(
            "method={method} route={route} status={} elapsed_ms={}{trace}",
            status.as_u16(),
            elapsed.as_millis(),
        ),
    );
    response
}
