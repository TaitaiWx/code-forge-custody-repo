package http

import (
	"context"
	"fmt"
	"io"
	"net/http"
	"runtime"
	"strconv"
	"sync/atomic"
	"time"

	"github.com/fengwenxuan/forged/internal/backup"
	"github.com/fengwenxuan/forged/internal/metrics"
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

// recordLoginOutcome feeds forged_login_attempts_failed_total: any password
// or 2FA-code login rejected with 401 (bad credentials / code) or 429
// (throttled — still an attempt). Hooked from the request-log middleware so
// the auth handlers stay metrics-agnostic.
func recordLoginOutcome(r *http.Request, status int) {
	if r.Method != http.MethodPost {
		return
	}
	switch r.URL.Path {
	case "/api/auth/login", "/api/auth/login/totp":
	default:
		return
	}
	if status == http.StatusUnauthorized || status == http.StatusTooManyRequests {
		metrics.LoginFailed()
	}
}

// unixOrZero parses a store timestamp (RFC 3339) into unix seconds; "" or
// unparsable = 0 ("never").
func unixOrZero(ts string) int64 {
	if ts == "" {
		return 0
	}
	t, err := time.Parse(time.RFC3339Nano, ts)
	if err != nil {
		return 0
	}
	return t.Unix()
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
	if h.CI != nil {
		s := h.CI.Stats()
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
	if h.Store != nil {
		ctx, cancel := context.WithTimeout(r.Context(), time.Second)
		queued, online, err := h.Store.RunnerQueueStats(ctx)
		cancel()
		if err == nil {
			out("# HELP forged_ci_runner_queued_jobs Active jobs waiting for an independent runner.\n")
			out("# TYPE forged_ci_runner_queued_jobs gauge\n")
			out("forged_ci_runner_queued_jobs %d\n", queued)
			out("# HELP forged_ci_runners_online Enabled independent runners with a recent heartbeat.\n")
			out("# TYPE forged_ci_runners_online gauge\n")
			out("forged_ci_runners_online %d\n", online)
		}
		var nUsers, nRepos, nSess, nWebhooksFailing int
		_ = h.Store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM users`).Scan(&nUsers)
		_ = h.Store.DB().QueryRowContext(r.Context(), `SELECT COUNT(*) FROM repos`).Scan(&nRepos)
		_ = h.Store.DB().QueryRowContext(r.Context(),
			`SELECT COUNT(*) FROM sessions WHERE expires_at > ?`, time.Now().UTC().Format(time.RFC3339Nano)).Scan(&nSess)
		_ = h.Store.DB().QueryRowContext(r.Context(),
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

		// Audit sinks: per-sink last successful / failed delivery, persisted
		// by internal/auditsink (MarkAuditSinkOK/Err) so restarts don't reset
		// them. Alert when last_error > last_ok (latest delivery failed).
		sinks, _ := h.Store.ListAuditSinks(r.Context())
		out("# HELP forged_audit_sink_last_ok_seconds Unix time of the last successful delivery per audit sink (0 = never).\n")
		out("# TYPE forged_audit_sink_last_ok_seconds gauge\n")
		for _, sk := range sinks {
			if sk.Enabled {
				out("forged_audit_sink_last_ok_seconds{sink=%q,kind=%q} %d\n",
					strconv.FormatInt(sk.ID, 10), sk.Kind, unixOrZero(sk.LastOKAt))
			}
		}
		out("# HELP forged_audit_sink_last_error_seconds Unix time of the last failed delivery per audit sink (0 = never).\n")
		out("# TYPE forged_audit_sink_last_error_seconds gauge\n")
		for _, sk := range sinks {
			if sk.Enabled {
				out("forged_audit_sink_last_error_seconds{sink=%q,kind=%q} %d\n",
					strconv.FormatInt(sk.ID, 10), sk.Kind, unixOrZero(sk.LastErrAt))
			}
		}
	}

	// Backups: newest of (archive written by this process, newest archive
	// on disk) so the gauge survives restarts and counts manual backups.
	lastBackup := metrics.LastBackupUnix()
	if files, _ := backup.List(h.BackupsDir, false); len(files) > 0 {
		if ts := files[0].CreatedAt.Unix(); ts > lastBackup {
			lastBackup = ts
		}
	}
	out("# HELP forged_last_backup_seconds Unix time of the newest local backup archive (0 = none yet).\n")
	out("# TYPE forged_last_backup_seconds gauge\n")
	out("forged_last_backup_seconds %d\n", lastBackup)
	out("# HELP forged_backup_interval_seconds Scheduled backup interval in seconds (0 = disabled).\n")
	out("# TYPE forged_backup_interval_seconds gauge\n")
	out("forged_backup_interval_seconds %d\n", int64(h.backupScheduleHours)*3600)
	out("# HELP forged_backup_mirror_failed_total Off-site backup mirror uploads that failed (FORGED_BACKUP_TARGETS).\n")
	out("# TYPE forged_backup_mirror_failed_total counter\n")
	out("forged_backup_mirror_failed_total %d\n", metrics.BackupMirrorFailedTotal())

	// Security
	out("# HELP forged_login_attempts_failed_total Rejected password/2FA login attempts (401 or throttled 429).\n")
	out("# TYPE forged_login_attempts_failed_total counter\n")
	out("forged_login_attempts_failed_total %d\n", metrics.LoginFailedTotal())
}

var processStart = time.Now()
