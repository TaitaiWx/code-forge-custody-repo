mod http;

use std::{
    collections::HashMap,
    sync::atomic::{AtomicBool, Ordering},
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use axum::{
    Router,
    http::{HeaderName, HeaderValue},
};
use forged::config::OpenTelemetryConfig;
use opentelemetry::{KeyValue, trace::TracerProvider};
use opentelemetry_otlp::{Protocol, WithExportConfig, WithHttpConfig};
use opentelemetry_sdk::{
    Resource,
    error::OTelSdkResult,
    trace::{Sampler, SdkTracerProvider, SpanData, SpanExporter},
};
use reqwest::{blocking::Client, redirect::Policy};
use url::Url;

use crate::VERSION;

use super::logs::{self, Level};

pub(super) use http::request_trace_id;

const EXPORT_TIMEOUT: Duration = Duration::from_secs(4);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

pub(crate) struct Telemetry {
    provider: SdkTracerProvider,
}

impl Telemetry {
    pub(crate) async fn configure(config: &OpenTelemetryConfig) -> Option<Self> {
        if matches!(config.exporter.as_str(), "" | "off" | "false" | "0") {
            return None;
        }
        let config = config.clone();
        // The SDK batch worker exports with a blocking HTTP client. Set it
        // up off the async runtime so error paths can drop the client there.
        match tokio::task::spawn_blocking(move || Self::new(&config)).await {
            Ok(Ok(telemetry)) => Some(telemetry),
            Ok(Err(error)) => {
                eprintln!("OpenTelemetry setup failed: {error}");
                None
            }
            Err(_) => {
                eprintln!("OpenTelemetry setup task failed");
                None
            }
        }
    }

    fn new(config: &OpenTelemetryConfig) -> Result<Self> {
        let resource = Resource::builder()
            .with_service_name("forged")
            .with_attribute(KeyValue::new("service.version", VERSION))
            .build();
        let builder = SdkTracerProvider::builder()
            .with_resource(resource)
            .with_sampler(Sampler::ParentBased(Box::new(Sampler::TraceIdRatioBased(
                config.sample,
            ))));
        let provider = match config.exporter.as_str() {
            "stdout" => builder.with_batch_exporter(StdoutExporter::default()),
            "otlp" | "otlphttp" => builder.with_batch_exporter(otlp_exporter(config)?),
            _ => bail!("unknown FORGED_OTEL_EXPORTER, expected otlp, stdout, or off"),
        }
        .build();
        eprintln!(
            "OpenTelemetry tracing enabled (exporter={}, root sampling={})",
            config.exporter, config.sample,
        );
        Ok(Self { provider })
    }

    pub(crate) fn instrument(&self, app: Router) -> Router {
        app.layer(axum::middleware::from_fn_with_state(
            self.provider.tracer("forged.http"),
            http::trace_request,
        ))
    }

    pub(crate) async fn shutdown(self) {
        let result = tokio::task::spawn_blocking(move || {
            self.provider.shutdown_with_timeout(SHUTDOWN_TIMEOUT)
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            eprintln!("OpenTelemetry could not flush all traces before shutdown");
        }
    }
}

#[derive(Debug, Default)]
struct StdoutExporter {
    resource: opentelemetry_proto::transform::common::tonic::ResourceAttributesWithSchema,
}

impl SpanExporter for StdoutExporter {
    async fn export(&self, spans: Vec<SpanData>) -> OTelSdkResult {
        use opentelemetry_proto::{
            tonic::collector::trace::v1::ExportTraceServiceRequest,
            transform::trace::tonic::group_spans_by_resource_and_scope,
        };
        use std::io::Write;
        let batch = ExportTraceServiceRequest {
            resource_spans: group_spans_by_resource_and_scope(spans, &self.resource),
        };
        let mut output = std::io::stdout().lock();
        serde_json::to_writer(&mut output, &batch)
            .and_then(|()| writeln!(output).map_err(serde_json::Error::io))
            .map_err(|err| opentelemetry_sdk::error::OTelSdkError::InternalFailure(err.to_string()))
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.resource = resource.into();
    }
}

#[derive(Debug)]
struct OtlpExporter {
    inner: opentelemetry_otlp::SpanExporter,
    failing: AtomicBool,
}

impl SpanExporter for OtlpExporter {
    async fn export(&self, spans: Vec<SpanData>) -> OTelSdkResult {
        let result = self.inner.export(spans).await;
        let failing = result.is_err();
        if self.failing.swap(failing, Ordering::Relaxed) != failing {
            let (level, message) = if failing {
                (Level::Warn, "OpenTelemetry collector export failed")
            } else {
                (Level::Info, "OpenTelemetry collector export recovered")
            };
            eprintln!("{message}");
            logs::record(level, message, format_args!(""));
        }
        result
    }

    fn set_resource(&mut self, resource: &Resource) {
        self.inner.set_resource(resource);
    }

    fn shutdown_with_timeout(&self, timeout: Duration) -> OTelSdkResult {
        self.inner.shutdown_with_timeout(timeout)
    }

    fn force_flush(&self) -> OTelSdkResult {
        self.inner.force_flush()
    }
}

fn otlp_exporter(config: &OpenTelemetryConfig) -> Result<OtlpExporter> {
    let endpoint = collector_endpoint(&config.endpoint)?;
    let headers = collector_headers(&config.headers)?;
    let client = Client::builder()
        .redirect(Policy::none())
        .connect_timeout(Duration::from_secs(2))
        .timeout(EXPORT_TIMEOUT)
        .build()
        .context("create OpenTelemetry HTTP client")?;
    let mut exporter = opentelemetry_otlp::SpanExporter::builder()
        .with_http()
        .with_protocol(Protocol::HttpBinary)
        .with_http_client(client)
        .with_timeout(EXPORT_TIMEOUT)
        .with_headers(headers);
    if let Some(endpoint) = endpoint {
        exporter = exporter.with_endpoint(endpoint);
    }
    let inner = exporter
        .build()
        .context("configure the OpenTelemetry OTLP exporter")?;
    Ok(OtlpExporter {
        inner,
        failing: AtomicBool::new(false),
    })
}

fn collector_endpoint(value: &str) -> Result<Option<String>> {
    if value.is_empty() {
        return Ok(None);
    }
    let url = if value.contains("://") {
        Url::parse(value)
    } else {
        Url::parse(&format!("http://{value}"))
    };
    let mut url = url.context("invalid FORGED_OTEL_ENDPOINT URL")?;
    ensure!(
        matches!(url.scheme(), "http" | "https")
            && url.has_host()
            && url.username().is_empty()
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none(),
        "FORGED_OTEL_ENDPOINT must be an HTTP(S) collector address without credentials, query, or fragment"
    );
    if url.path() == "/" {
        url.set_path("/v1/traces");
    }
    Ok(Some(url.into()))
}

fn collector_headers(value: &str) -> Result<HashMap<String, String>> {
    let mut headers = HashMap::new();
    for (name, value) in value.split(',').filter_map(|item| item.split_once('=')) {
        let (name, value) = (name.trim(), value.trim());
        if name.is_empty() {
            continue;
        }
        let name =
            HeaderName::from_bytes(name.as_bytes()).context("invalid FORGED_OTEL_HEADERS name")?;
        HeaderValue::from_str(value).context("invalid FORGED_OTEL_HEADERS value")?;
        headers.insert(name.as_str().to_owned(), value.to_owned());
    }
    Ok(headers)
}
