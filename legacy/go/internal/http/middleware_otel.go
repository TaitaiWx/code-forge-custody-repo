package http

import (
	"net/http"

	"go.opentelemetry.io/otel/attribute"
	"go.opentelemetry.io/otel/codes"

	otelpkg "github.com/fengwenxuan/forged/internal/otel"
)

// otelMiddleware wraps every request in a span. No-op if tracing is disabled
// (Tracer() returns a no-op tracer when SetTracerProvider hasn't been called).
//
// Skips noisy paths (health probes, static assets, smart-http git which has its
// own per-protocol tracing in internal/http/githttp if we add it later).
func otelMiddleware(next http.Handler) http.Handler {
	tracer := otelpkg.Tracer("forged.http")
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		path := r.URL.Path
		if path == "/healthz" || path == "/readyz" || path == "/livez" || path == "/api/health" {
			next.ServeHTTP(w, r)
			return
		}
		if len(path) > 8 && path[:8] == "/assets/" {
			next.ServeHTTP(w, r)
			return
		}
		ctx, span := tracer.Start(r.Context(), r.Method+" "+path,
			otelpkg.WithSpanKind(otelpkg.SpanKindServer),
			otelpkg.WithAttributes(
				attribute.String("http.method", r.Method),
				attribute.String("http.target", path),
			),
		)
		defer span.End()
		rec := &statusRecorder{ResponseWriter: w}
		next.ServeHTTP(rec, r.WithContext(ctx))
		span.SetAttributes(attribute.Int("http.status_code", rec.status))
		if rec.status >= 500 {
			span.SetStatus(codes.Error, "5xx")
		}
	})
}
