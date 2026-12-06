package http

import (
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// Default 25 MiB max request body. Git pack uploads + release asset uploads
// are streamed and bypass this via dedicated routes that read directly from
// r.Body without going through the limit middleware (see exemptPaths below).
const defaultMaxBodyBytes = 25 << 20

// bodyLimitMiddleware caps request bodies at `n` bytes for everything except
// streaming endpoints. Returns 413 if the limit is hit.
func bodyLimitMiddleware(n int64) func(http.Handler) http.Handler {
	exempt := []string{
		".git/",              // smart-http git upload/receive
		"/api/ci/artifacts/", // CI artifact upload
		"/releases/",         // release asset upload
		"/api/admin/system/backups/restore",
	}
	return func(next http.Handler) http.Handler {
		return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if r.Method == http.MethodPut && r.URL.Path == "/api/ci/workflow-cache" {
				next.ServeHTTP(w, r)
				return
			}
			for _, p := range exempt {
				if strings.Contains(r.URL.Path, p) {
					next.ServeHTTP(w, r)
					return
				}
			}
			r.Body = http.MaxBytesReader(w, r.Body, n)
			next.ServeHTTP(w, r)
		})
	}
}

// statusRecorder wraps http.ResponseWriter to capture the status code + bytes
// written, so the request log middleware can report them.
type statusRecorder struct {
	http.ResponseWriter
	status int
	bytes  int
}

func (s *statusRecorder) WriteHeader(code int) {
	s.status = code
	s.ResponseWriter.WriteHeader(code)
}

func (s *statusRecorder) Write(b []byte) (int, error) {
	if s.status == 0 {
		s.status = http.StatusOK
	}
	n, err := s.ResponseWriter.Write(b)
	s.bytes += n
	return n, err
}

// Flush propagates Flush so SSE/streaming handlers still work behind the wrapper.
func (s *statusRecorder) Flush() {
	if f, ok := s.ResponseWriter.(http.Flusher); ok {
		f.Flush()
	}
}

// requestLogMiddleware emits one slog INFO line per request (and flows into
// the admin "system → logs" panel via the capture handler). Static assets
// are skipped so the log isn't drowned by JS/CSS fetches.
func requestLogMiddleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// Skip noise: SPA static assets and health checks.
		path := r.URL.Path
		if strings.HasPrefix(path, "/assets/") || path == "/api/health" ||
			path == "/healthz" || path == "/readyz" || path == "/livez" {
			next.ServeHTTP(w, r)
			return
		}
		start := time.Now()
		rec := &statusRecorder{ResponseWriter: w}
		next.ServeHTTP(rec, r)
		dur := time.Since(start)

		// Truncate query strings >100 chars to keep log lines compact.
		raw := r.URL.RawQuery
		switch strings.TrimSuffix(path, "/") {
		case "/reset", "/verify-email", "/api/auth/verify-email":
			raw = ""
		default:
			if strings.HasPrefix(path, "/api/auth/oidc/") && strings.HasSuffix(path, "/callback") {
				raw = ""
			}
		}
		if len(raw) > 100 {
			raw = raw[:100] + "…"
		}

		recordRequest(rec.status, dur)
		recordLoginOutcome(r, rec.status)
		actor := ""
		if u := auth.FromContext(r.Context()); u != nil {
			actor = u.Username
		}
		level := slog.LevelInfo
		if rec.status >= 500 {
			level = slog.LevelError
		} else if rec.status >= 400 {
			level = slog.LevelWarn
		}
		slog.LogAttrs(r.Context(), level, "http",
			slog.String("method", r.Method),
			slog.String("path", path),
			slog.String("query", raw),
			slog.Int("status", rec.status),
			slog.Int("bytes", rec.bytes),
			slog.Duration("dur", dur),
			slog.String("actor", actor),
			slog.String("ip", httpx.ClientIP(r)),
		)
	})
}
