package http

import (
	"crypto/rand"
	"crypto/subtle"
	"encoding/hex"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// CSRF cookie name + header name. The cookie is NOT HttpOnly (the JS bundle
// must read it to copy into the request header). It IS SameSite=Lax to
// neutralize cross-site form submissions, and Secure when behind TLS.
const (
	csrfCookie = httpx.CSRFCookieName
	csrfHeader = "X-CSRF-Token"
)

// csrfMiddleware enforces double-submit token on state-changing requests.
// Exempt paths:
//   - GET/HEAD/OPTIONS (safe methods)
//   - /api/auth/login (no session cookie yet — login itself bootstraps the CSRF cookie)
//   - bearer-token requests (Authorization: Bearer ... → API tokens, not browser sessions)
//   - smart-HTTP git endpoints (auth via Basic, used by git CLI not browsers)
//   - /internal/check-push (token-auth from local hook)
//   - /api/ci/artifacts/* (token-auth from CI runner)
//   - /api/mcp/v1 (designed for non-browser clients with API token)
func (h *Handler) csrfMiddleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		// Always (re)set cookie if missing — gives every browser a token
		// without needing a separate /api/csrf endpoint.
		token := readCSRFCookie(r)
		if token == "" {
			token = newCSRFToken()
			setCSRFCookie(w, r, token)
		}

		// Safe methods: no enforcement.
		if r.Method == http.MethodGet || r.Method == http.MethodHead || r.Method == http.MethodOptions {
			next.ServeHTTP(w, r)
			return
		}
		// Exempt paths.
		if csrfExempt(r) {
			next.ServeHTTP(w, r)
			return
		}
		// Bearer token = non-browser; skip CSRF.
		if strings.HasPrefix(r.Header.Get("Authorization"), "Bearer ") {
			next.ServeHTTP(w, r)
			return
		}
		got := r.Header.Get(csrfHeader)
		if got == "" {
			httpx.WriteError(w, http.StatusForbidden, "missing "+csrfHeader+" header")
			return
		}
		if subtle.ConstantTimeCompare([]byte(got), []byte(token)) != 1 {
			httpx.WriteError(w, http.StatusForbidden, "csrf token mismatch")
			return
		}
		next.ServeHTTP(w, r)
	})
}

func csrfExempt(r *http.Request) bool {
	p := r.URL.Path
	switch {
	case p == "/api/auth/login":
		return true
	case p == "/api/auth/login/totp":
		return true
	case p == "/api/auth/register":
		return true
	case p == "/api/setup/init":
		return true
	case p == "/api/auth/forgot-password":
		return true
	case p == "/api/auth/reset-password":
		return true
	case p == "/api/auth/verify-email":
		return true
	case strings.HasPrefix(p, "/internal/"):
		return true
	case strings.HasPrefix(p, "/api/ci/artifacts/"):
		return true
	case strings.HasPrefix(p, "/api/runners/"):
		// Runners use Bearer tokens (forged_runner_*) and per-job tokens; the
		// Bearer-check in the middleware already exempts these, but listing
		// the path prefix explicitly here documents intent.
		return true
	case p == "/api/mcp/v1":
		return true
	case strings.Contains(p, ".git/"): // smart-http git
		return true
	case p == "/v2" || strings.HasPrefix(p, "/v2/"): // Docker registry v2
		return true
	case strings.HasPrefix(p, "/api/registry/"): // npm / maven / pypi
		return true
	case strings.HasPrefix(p, "/api/auth/saml/") && strings.HasSuffix(p, "/acs"): // SAML ACS callback
		return true
	}
	return false
}

func readCSRFCookie(r *http.Request) string {
	c, err := r.Cookie(csrfCookie)
	if err != nil {
		return ""
	}
	return c.Value
}

func setCSRFCookie(w http.ResponseWriter, r *http.Request, token string) {
	// Use auth.IsHTTPSRequest so we honor X-Forwarded-Proto from reverse
	// proxies; otherwise the Secure flag is missing on every TLS-terminated
	// deployment (the common case in production).
	http.SetCookie(w, &http.Cookie{
		Name:     csrfCookie,
		Value:    token,
		Path:     "/",
		HttpOnly: false, // must be readable by JS
		SameSite: http.SameSiteLaxMode,
		Secure:   auth.IsHTTPSRequest(r),
		MaxAge:   60 * 60 * 24 * 30, // 30 days
	})
}

func newCSRFToken() string {
	b := make([]byte, 24)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}
