package http

import (
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
)

// securityHeadersMiddleware sets headers that protect users from common web
// attacks. Headers are set on every response — they're tiny and skipping them
// "for performance" is the kind of mistake that lands on a CVE list.
//
// What and why:
//   - Strict-Transport-Security: only when the request arrived over HTTPS.
//     Tells the browser to refuse HTTP for this domain for 1 year. Critical
//     when behind a TLS-terminating reverse proxy — without it a user who
//     visits http://forge.example.com first can be MITM'd before the redirect.
//   - X-Content-Type-Options: nosniff — stops IE/Chrome from guessing
//     content-type and executing user-uploaded files as scripts.
//   - X-Frame-Options: DENY — refuses to render in an iframe; defends against
//     clickjacking on admin actions. Use frame-ancestors CSP instead if you
//     ever need to embed a forged page somewhere trusted.
//   - Referrer-Policy: no-referrer-when-downgrade — minimum sane default;
//     never leak https URLs to http third parties.
//
// Note: we do NOT set Content-Security-Policy here. The frontend bundles
// inline styles and a couple of inline script bootstraps; a strict CSP would
// need careful nonce wiring and is a project of its own.
func securityHeadersMiddleware(next http.Handler) http.Handler {
	return http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		h := w.Header()
		if auth.IsHTTPSRequest(r) {
			// max-age=31536000 (1y) + includeSubDomains is the modern baseline.
			// Skipping `preload` so admins can opt in via HSTS preload list themselves.
			h.Set("Strict-Transport-Security", "max-age=31536000; includeSubDomains")
		}
		// X-Content-Type-Options is already set on some 4xx responses; setting
		// it here makes it apply to every response uniformly.
		if h.Get("X-Content-Type-Options") == "" {
			h.Set("X-Content-Type-Options", "nosniff")
		}
		if h.Get("X-Frame-Options") == "" {
			h.Set("X-Frame-Options", "DENY")
		}
		switch r.URL.Path {
		case "/reset", "/reset/", "/verify-email", "/verify-email/":
			h.Set("Referrer-Policy", "no-referrer")
			h.Set("Cache-Control", "private, no-store")
		default:
			if h.Get("Referrer-Policy") == "" {
				h.Set("Referrer-Policy", "no-referrer-when-downgrade")
			}
		}
		next.ServeHTTP(w, r)
	})
}
