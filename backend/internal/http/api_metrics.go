package http

import (
	"fmt"
	"io"
	"net/http"
	"runtime"
	"sync/atomic"
	"time"

	"github.com/fengwenxuan/forged/internal/version"
)

// /metrics endpoint emits Prometheus text exposition format. No external deps;
// we only count what matters for an SRE: HTTP requests, CI queue, sessions,
// goroutines, GC, uptime. Auth: open by default (read-only); behind a reverse
// proxy you should restrict it via firewall / IP allowlist.

// HTTP request counters keyed by status class (2xx/3xx/4xx/5xx).
type httpCounters struct {
	c2xx atomic.Uint64
	c3xx atomic.Uint64
	c4xx atomic.Uint64
	c5xx atomic.Uint64

	// Histogram-ish: bucket counts of duration in ms (cumulative buckets).
	// 5, 25, 100, 500, 2000, +Inf.
	bucket5    atomic.Uint64
	bucket25   atomic.Uint64
	bucket100  atomic.Uint64
	bucket500  atomic.Uint64
	bucket2000 atomic.Uint64
	bucketInf  atomic.Uint64
	durSumMs   atomic.Uint64
}

var globalCounters httpCounters

// recordRequest is called from the request log middleware after each response.
func recordRequest(status int, dur time.Duration) {
	switch {
	case status >= 500:
		globalCounters.c5xx.Add(1)
	case status >= 400:
		globalCounters.c4xx.Add(1)
	case status >= 300:
		globalCounters.c3xx.Add(1)
	default:
		globalCounters.c2xx.Add(1)
	}
	ms := uint64(dur.Milliseconds())
	globalCounters.durSumMs.Add(ms)
	// Cumulative buckets: a request <= 5ms increments all later buckets too.
	globalCounters.bucketInf.Add(1)
	if ms <= 2000 {
		globalCounters.bucket2000.Add(1)
	}
	if ms <= 500 {
		globalCounters.bucket500.Add(1)
	}
	if ms <= 100 {
		globalCounters.bucket100.Add(1)
	}
	if ms <= 25 {
		globalCounters.bucket25.Add(1)
	}
	if ms <= 5 {
		globalCounters.bucket5.Add(1)
	}
}

// handleMetrics is intentionally NOT admin-gated: ops needs scrape access.
// It is exempt from CSRF because it's GET only.
func (h *Handler) handleMetrics(w http.ResponseWriter, r *http.Request) {
	var ms runtime.MemStats
	runtime.ReadMemStats(&ms)
	w.Header().Set("Content-Type", "text/plain; version=0.0.4; charset=utf-8")

	out := func(format string, a ...any) {
		_, _ = io.WriteString(w, fmt.Sprintf(format, a...))
	}

	// Build info — labels make Grafana dashboards filterable across versions.
	out("# HELP forged_build_info Build version (constant 1).\n")
	out("# TYPE forged_build_info gauge\n")
	out("forged_build_info{version=%q,go=%q} 1\n", version.Version, runtime.Version())

	// Process / runtime
	out("# HELP forged_uptime_seconds Process uptime in seconds.\n")
	out("# TYPE forged_uptime_seconds gauge\n")
	out("forged_uptime_seconds %d\n", int64(time.Since(processStart).Seconds()))

	out("# HELP forged_go_goroutines Current goroutine count.\n")
	out("# TYPE forged_go_goroutines gauge\n")
	out("forged_go_goroutines %d\n", runtime.NumGoroutine())

	out("# HELP forged_go_memstats_heap_inuse_bytes Heap bytes in use.\n")
	out("# TYPE forged_go_memstats_heap_inuse_bytes gauge\n")
	out("forged_go_memstats_heap_inuse_bytes %d\n", ms.HeapInuse)

	out("# HELP forged_go_memstats_heap_alloc_bytes Bytes allocated and not yet freed.\n")
	out("# TYPE forged_go_memstats_heap_alloc_bytes gauge\n")
	out("forged_go_memstats_heap_alloc_bytes %d\n", ms.HeapAlloc)

	out("# HELP forged_go_gc_count_total Number of completed GC cycles.\n")
	out("# TYPE forged_go_gc_count_total counter\n")
	out("forged_go_gc_count_total %d\n", ms.NumGC)

	// HTTP
	out("# HELP forged_http_requests_total HTTP requests served, grouped by status class.\n")
	out("# TYPE forged_http_requests_total counter\n")
	out("forged_http_requests_total{class=\"2xx\"} %d\n", globalCounters.c2xx.Load())
	out("forged_http_requests_total{class=\"3xx\"} %d\n", globalCounters.c3xx.Load())
	out("forged_http_requests_total{class=\"4xx\"} %d\n", globalCounters.c4xx.Load())
	out("forged_http_requests_total{class=\"5xx\"} %d\n", globalCounters.c5xx.Load())

	out("# HELP forged_http_duration_ms Histogram of HTTP request durations (ms).\n")
	out("# TYPE forged_http_duration_ms histogram\n")
	out("forged_http_duration_ms_bucket{le=\"5\"} %d\n", globalCounters.bucket5.Load())
	out("forged_http_duration_ms_bucket{le=\"25\"} %d\n", globalCounters.bucket25.Load())
	out("forged_http_duration_ms_bucket{le=\"100\"} %d\n", globalCounters.bucket100.Load())
	out("forged_http_duration_ms_bucket{le=\"500\"} %d\n", globalCounters.bucket500.Load())
	out("forged_http_duration_ms_bucket{le=\"2000\"} %d\n", globalCounters.bucket2000.Load())
	out("forged_http_duration_ms_bucket{le=\"+Inf\"} %d\n", globalCounters.bucketInf.Load())
	out("forged_http_duration_ms_sum %d\n", globalCounters.durSumMs.Load())
	out("forged_http_duration_ms_count %d\n", globalCounters.bucketInf.Load())

	// CI engine
	if h.ci != nil {
		s := h.ci.Stats()
		out("# HELP forged_ci_workers Configured CI worker count.\n")
		out("# TYPE forged_ci_workers gauge\n")
		out("forged_ci_workers %d\n", s.Workers)
		out("# HELP forged_ci_queue_depth Pipelines waiting in the queue.\n")
		out("# TYPE forged_ci_queue_depth gauge\n")
		out("forged_ci_queue_depth %d\n", s.QueueDepth)
		out("# HELP forged_ci_active_jobs Jobs currently executing.\n")
		out("# TYPE forged_ci_active_jobs gauge\n")
		out("forged_ci_active_jobs %d\n", s.IssuedTokens)
	}

	// Domain counters from DB.
	if h.store != nil {
		var nUsers, nRepos, nSess, nWebhooksFailing int
		_ = h.store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM users`).Scan(&nUsers)
		_ = h.store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM repos`).Scan(&nRepos)
		_ = h.store.DB().QueryRowContext(r.Context(),
			`SELECT COUNT(*) FROM sessions WHERE expires_at > ?`, time.Now().UTC().Format(time.RFC3339Nano)).Scan(&nSess)
		_ = h.store.DB().QueryRowContext(r.Context(),
			`SELECT COUNT(*) FROM webhook_deliveries WHERE status='failed'`).Scan(&nWebhooksFailing)
		out("# HELP forged_users Total users.\n")
		out("# TYPE forged_users gauge\n")
		out("forged_users %d\n", nUsers)
		out("# HELP forged_repos Total repos.\n")
		out("# TYPE forged_repos gauge\n")
		out("forged_repos %d\n", nRepos)
		out("# HELP forged_active_sessions Currently valid sessions.\n")
		out("# TYPE forged_active_sessions gauge\n")
		out("forged_active_sessions %d\n", nSess)
		out("# HELP forged_webhook_deliveries_failed_total Webhook deliveries that exhausted their retry budget.\n")
		out("# TYPE forged_webhook_deliveries_failed_total counter\n")
		out("forged_webhook_deliveries_failed_total %d\n", nWebhooksFailing)
	}
}

var processStart = time.Now()
