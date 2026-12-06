package httpx

import (
	"net"
	"net/http"
	"net/netip"

	chimw "github.com/go-chi/chi/v5/middleware"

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
	if ip := chimw.GetClientIP(r.Context()); ip != "" {
		return ip
	}
	if host, _, err := net.SplitHostPort(r.RemoteAddr); err == nil {
		return host
	}
	if ip, err := netip.ParseAddr(r.RemoteAddr); err == nil {
		return ip.Unmap().String()
	}
	return ""
}
