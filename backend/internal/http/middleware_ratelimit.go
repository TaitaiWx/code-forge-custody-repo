package http

import (
	"context"
	"log/slog"
	"net/http"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"github.com/fengwenxuan/forged/internal/auth"
)

// --- Maintenance mode middleware ---
//
// Reads site_settings.maintenance every minute (cached). When enabled, blocks
// every request that mutates state (POST/PUT/PATCH/DELETE) unless the actor
// is a site admin.

type maintCache struct {
	mu       sync.RWMutex
	enabled  bool
	msg      string
	loadedAt time.Time
}

func (h *Handler) maintenanceMiddleware(next http.Handler) http.Handler {
	cache := &maintCache{}
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// Only block writes — reads/HEAD always allowed.
		method := r.Method
		isWrite := method != http.MethodGet && method != http.MethodHead && method != http.MethodOptions
		if !isWrite {
			next.ServeHTTP(w, r)
			return
		}
		// Skip the toggle endpoint itself so admin can disable maintenance.
		if r.URL.Path == "/api/admin/maintenance" {
			next.ServeHTTP(w, r)
			return
		}
		cache.mu.RLock()
		stale := time.Since(cache.loadedAt) > 30*time.Second
		enabled := cache.enabled
		msg := cache.msg
		cache.mu.RUnlock()
		if stale {
			ss, err := h.store.GetSiteSettings(r.Context())
			if err == nil {
				cache.mu.Lock()
				cache.enabled = ss.Maintenance
				cache.msg = ss.MaintenanceMsg
				cache.loadedAt = time.Now()
				cache.mu.Unlock()
				enabled = ss.Maintenance
				msg = ss.MaintenanceMsg
			}
		}
		if !enabled {
			next.ServeHTTP(w, r)
			return
		}
		u := auth.FromContext(r.Context())
		if u != nil && u.IsAdmin {
			next.ServeHTTP(w, r)
			return
		}
		writeError(w, http.StatusServiceUnavailable, msg)
	})
}

// --- Rate limit middleware (simple token bucket per remote IP for /api/) ---

type bucket struct {
	tokens   float64
	lastFill time.Time
}

type rateLimiter struct {
	mu      sync.Mutex
	buckets map[string]*bucket
	rate    float64 // tokens per second
	burst   float64
}

func newRateLimiter(rps, burst float64) *rateLimiter {
	return &rateLimiter{buckets: make(map[string]*bucket), rate: rps, burst: burst}
}

// take returns true if a token was available for the given key.
func (rl *rateLimiter) take(key string) bool {
	now := time.Now()
	rl.mu.Lock()
	defer rl.mu.Unlock()
	b, ok := rl.buckets[key]
	if !ok {
		b = &bucket{tokens: rl.burst, lastFill: now}
		rl.buckets[key] = b
	}
	elapsed := now.Sub(b.lastFill).Seconds()
	b.tokens += elapsed * rl.rate
	if b.tokens > rl.burst {
		b.tokens = rl.burst
	}
	b.lastFill = now
	if b.tokens < 1 {
		return false
	}
	b.tokens -= 1
	return true
}

// rateLimitMiddleware enforces a token-bucket rate limit on /api/ paths.
// Round 30: keyed by user-id when authenticated (so each PAT/session has its
// own bucket), falling back to IP for anonymous requests. Admin users bypass.
// Authenticated users get 4× the default budget (legit clients can be busy).
//
// Test-only escape hatch: set FORGED_DISABLE_RATE_LIMIT=1 to make this
// middleware a no-op. The scenario suite hits dozens of endpoints back-to-
// back from the same loopback IP — without the bypass we'd false-positive
// 429 once burst is exhausted, masking the real bugs we're trying to catch.
// Production must NEVER set this (don't put the env var in your deploy
// manifest).
func (h *Handler) rateLimitMiddleware(rps, burst float64) func(next http.Handler) http.Handler {
	if v := strings.ToLower(os.Getenv("FORGED_DISABLE_RATE_LIMIT")); v == "1" || v == "true" || v == "yes" {
		slog.Warn("FORGED_DISABLE_RATE_LIMIT set — rate limiting disabled. Acceptable for tests; NEVER production.")
		return func(next http.Handler) http.Handler { return next }
	}
	anonRL := newRateLimiter(rps, burst)
	userRL := newRateLimiter(rps*4, burst*4)
	return func(next http.Handler) http.Handler {
		return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
			if !strings.HasPrefix(r.URL.Path, "/api/") {
				next.ServeHTTP(w, r)
				return
			}
			u := auth.FromContext(r.Context())
			if u != nil && u.IsAdmin {
				next.ServeHTTP(w, r)
				return
			}
			var rl *rateLimiter
			var key string
			if u != nil {
				rl = userRL
				key = "u:" + strconv.FormatInt(u.ID, 10)
			} else {
				rl = anonRL
				key = "ip:" + clientIP(r)
			}
			if !rl.take(key) {
				w.Header().Set("Retry-After", "1")
				writeError(w, http.StatusTooManyRequests, "rate limit exceeded")
				return
			}
			next.ServeHTTP(w, r)
		})
	}
}

func clientIP(r *http.Request) string {
	if v := r.Header.Get("X-Forwarded-For"); v != "" {
		if i := strings.IndexByte(v, ','); i >= 0 {
			return strings.TrimSpace(v[:i])
		}
		return strings.TrimSpace(v)
	}
	if v := r.Header.Get("X-Real-IP"); v != "" {
		return v
	}
	host := r.RemoteAddr
	if i := strings.LastIndex(host, ":"); i > 0 {
		host = host[:i]
	}
	return host
}

// no-op import sink so context isn't unused if we trim later
var _ = context.Background
