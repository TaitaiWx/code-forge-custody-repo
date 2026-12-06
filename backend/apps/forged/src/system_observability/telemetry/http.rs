use axum::{
    extract::{MatchedPath, Request, State},
    http::{HeaderMap, Method},
    middleware::Next,
    response::Response,
};
use opentelemetry::{
    Context, KeyValue,
    propagation::{Extractor, TextMapPropagator},
    trace::{SpanKind, Status, TraceContextExt, TraceId, Tracer},
};
use opentelemetry_sdk::{propagation::TraceContextPropagator, trace::SdkTracer};

pub(super) async fn trace_request(
    State(tracer): State<SdkTracer>,
    mut request: Request,
    next: Next,
) -> Response {
    let path = request.uri().path();
    if matches!(
        path,
        "/api/health" | "/healthz" | "/livez" | "/readyz" | "/metrics"
    ) || path.starts_with("/assets/")
    {
        return next.run(request).await;
    }
    let method = http_method(request.method());
    let route = request
        .extensions()
        .get::<MatchedPath>()
        .map(MatchedPath::as_str);
    let mut attributes = vec![
        KeyValue::new("http.request.method", method),
        KeyValue::new("http.method", method),
    ];
    let name = if let Some(route) = route {
        attributes.push(KeyValue::new("http.route", route.to_owned()));
        attributes.push(KeyValue::new("http.target", route.to_owned()));
        format!("{method} {route}")
    } else {
        method.to_owned()
    };
    let parent = TraceContextPropagator::new()
        .extract_with_context(&Context::new(), &Headers(request.headers()));
    let span = tracer
        .span_builder(name)
        .with_kind(SpanKind::Server)
        .with_attributes(attributes)
        .start_with_context(&tracer, &parent);
    let context = parent.with_span(span);
    request.extensions_mut().insert(context.clone());
    let response = next.run(request).await;
    let status = response.status();
    let span = context.span();
    span.set_attributes([
        KeyValue::new("http.response.status_code", i64::from(status.as_u16())),
        KeyValue::new("http.status_code", i64::from(status.as_u16())),
    ]);
    if status.is_server_error() {
        span.set_status(Status::error("5xx"));
    }
    span.end();
    response
}

pub(in crate::system_observability) fn request_trace_id(request: &Request) -> Option<TraceId> {
    let span = request.extensions().get::<Context>()?.span();
    let context = span.span_context();
    context.is_sampled().then(|| context.trace_id())
}

struct Headers<'a>(&'a HeaderMap);

impl Extractor for Headers<'_> {
    fn get(&self, key: &str) -> Option<&str> {
        self.0.get(key)?.to_str().ok()
    }

    fn keys(&self) -> Vec<&str> {
        self.0.keys().map(|name| name.as_str()).collect()
    }
}

fn http_method(method: &Method) -> &'static str {
    match *method {
        Method::GET => "GET",
        Method::HEAD => "HEAD",
        Method::POST => "POST",
        Method::PUT => "PUT",
        Method::PATCH => "PATCH",
        Method::DELETE => "DELETE",
        Method::OPTIONS => "OPTIONS",
        Method::TRACE => "TRACE",
        Method::CONNECT => "CONNECT",
        _ => "_OTHER",
    }
}
