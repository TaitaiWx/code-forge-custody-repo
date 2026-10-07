// Package otel wires up OpenTelemetry tracing for forged.
//
// Configure via env (off by default):
//
//	FORGED_OTEL_EXPORTER=otlp        # otlp | stdout | off (default off)
//	FORGED_OTEL_ENDPOINT=collector:4318
//	FORGED_OTEL_HEADERS=key=val,foo=bar   # auth headers (e.g. Honeycomb)
//	FORGED_OTEL_SAMPLE=0.1               # 0.0–1.0 trace ratio sampler
//
// Tracer is exposed via otel.Tracer("forged"). The HTTP middleware in
// middleware_otel.go wraps every request in a span with route + status.
package otel

import (
	"context"
	"fmt"
	"log/slog"
	"os"
	"strconv"
	"strings"

	"go.opentelemetry.io/otel"
	"go.opentelemetry.io/otel/exporters/otlp/otlptrace"
	"go.opentelemetry.io/otel/exporters/otlp/otlptrace/otlptracehttp"
	"go.opentelemetry.io/otel/exporters/stdout/stdouttrace"
	"go.opentelemetry.io/otel/sdk/resource"
	sdktrace "go.opentelemetry.io/otel/sdk/trace"
	semconv "go.opentelemetry.io/otel/semconv/v1.26.0"
	"go.opentelemetry.io/otel/trace"
)

// Setup initializes the global tracer provider per the env config above.
// Returns a shutdown func (call from main on exit). Returns nil-shutdown
// if tracing is disabled.
func Setup(ctx context.Context, version string) (shutdown func(context.Context) error, err error) {
	exporter := strings.ToLower(strings.TrimSpace(os.Getenv("FORGED_OTEL_EXPORTER")))
	if exporter == "" || exporter == "off" || exporter == "false" || exporter == "0" {
		return func(context.Context) error { return nil }, nil
	}

	var sp sdktrace.SpanExporter
	switch exporter {
	case "stdout":
		sp, err = stdouttrace.New(stdouttrace.WithPrettyPrint())
	case "otlp", "otlphttp":
		opts := []otlptracehttp.Option{}
		if endpoint := os.Getenv("FORGED_OTEL_ENDPOINT"); endpoint != "" {
			opts = append(opts, otlptracehttp.WithEndpoint(endpoint))
			if !strings.HasPrefix(endpoint, "https://") {
				opts = append(opts, otlptracehttp.WithInsecure())
			}
		}
		if hdrs := os.Getenv("FORGED_OTEL_HEADERS"); hdrs != "" {
			m := map[string]string{}
			for _, kv := range strings.Split(hdrs, ",") {
				if eq := strings.IndexByte(kv, '='); eq > 0 {
					m[strings.TrimSpace(kv[:eq])] = strings.TrimSpace(kv[eq+1:])
				}
			}
			opts = append(opts, otlptracehttp.WithHeaders(m))
		}
		sp, err = otlptrace.New(ctx, otlptracehttp.NewClient(opts...))
	default:
		return nil, fmt.Errorf("otel: unknown exporter %q (use otlp / stdout / off)", exporter)
	}
	if err != nil {
		return nil, fmt.Errorf("otel: build exporter: %w", err)
	}

	res, _ := resource.Merge(
		resource.Default(),
		resource.NewWithAttributes(
			semconv.SchemaURL,
			semconv.ServiceName("forged"),
			semconv.ServiceVersion(version),
		),
	)
	sampleRatio := 1.0
	if v := os.Getenv("FORGED_OTEL_SAMPLE"); v != "" {
		if f, err := strconv.ParseFloat(v, 64); err == nil && f >= 0 && f <= 1 {
			sampleRatio = f
		}
	}
	tp := sdktrace.NewTracerProvider(
		sdktrace.WithBatcher(sp),
		sdktrace.WithResource(res),
		sdktrace.WithSampler(sdktrace.TraceIDRatioBased(sampleRatio)),
	)
	otel.SetTracerProvider(tp)
	slog.Info("OpenTelemetry tracing enabled",
		"exporter", exporter,
		"endpoint", os.Getenv("FORGED_OTEL_ENDPOINT"),
		"sample", sampleRatio)
	return tp.Shutdown, nil
}

// Tracer returns the forged tracer for span creation.
func Tracer(name string) trace.Tracer {
	if name == "" {
		name = "forged"
	}
	return otel.Tracer(name)
}

// Re-export trace pkg so callers don't need a second import.
type Span = trace.Span

// Re-exports of common trace options.
var (
	WithSpanKind   = trace.WithSpanKind
	WithAttributes = trace.WithAttributes
	SpanKindServer = trace.SpanKindServer
	SpanKindClient = trace.SpanKindClient
)
