package httpx

import (
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
)

// --- Admin (site admin only) ---

func (h *Server) RequireAdmin(w http.ResponseWriter, r *http.Request) bool {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		WriteError(w, http.StatusForbidden, "site admin only")
		return false
	}
	return true
}

// UIDFromAuth returns (userID, isAdmin) from the request context. Tolerates
// `u == nil` — returns (0, false) — which is what every public-readable
// handler needs after we moved repo browsing out of the RequireUser middleware.
//
// Calling u.ID directly when u is nil panics the goroutine; the recover
// middleware catches it but by then no response has been written, so the
// client sees `curl: (52) Empty reply from server`. Scenario tests catch
// this; in-isolation unit tests don't, because they typically mock the
// authed user without exercising the "anonymous on public repo" path.
//
// Rule: every handler reachable from outside the RequireUser group MUST
// use this helper instead of `auth.FromContext(r.Context()).ID`.
func UIDFromAuth(r *http.Request) (int64, bool) {
	u := auth.FromContext(r.Context())
	if u == nil {
		return 0, false
	}
	return u.ID, u.IsAdmin
}

func ClientIP(r *http.Request) string {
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
