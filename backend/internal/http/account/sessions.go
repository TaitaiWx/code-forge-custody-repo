package account

import (
	"net/http"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// ---------- Active sessions ----------

type sessionDTO struct {
	ID         string `json:"id"` // truncated token (first 8 hex chars)
	Current    bool   `json:"current"`
	IP         string `json:"ip"`
	UserAgent  string `json:"user_agent"`
	CreatedAt  string `json:"created_at"`
	LastSeenAt string `json:"last_seen_at"`
	ExpiresAt  string `json:"expires_at"`
}

func (h *Handler) ListSessions(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	sessions, err := h.Store.ListSessionsForUser(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	current := auth.SessionToken(r)
	out := make([]sessionDTO, 0, len(sessions))
	for _, s := range sessions {
		out = append(out, sessionDTO{
			ID:         s.Token[:min(8, len(s.Token))],
			Current:    s.Token == current,
			IP:         s.IP,
			UserAgent:  s.UserAgent,
			CreatedAt:  s.CreatedAt.Format(time.RFC3339),
			LastSeenAt: s.LastSeenAt.Format(time.RFC3339),
			ExpiresAt:  s.ExpiresAt.Format(time.RFC3339),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) RevokeSession(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	prefix := chi.URLParam(r, "prefix")
	if len(prefix) < 4 {
		httpx.WriteError(w, http.StatusBadRequest, "session id too short")
		return
	}
	sessions, err := h.Store.ListSessionsForUser(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	for _, s := range sessions {
		if strings.HasPrefix(s.Token, prefix) {
			if err := h.Store.DeleteSession(r.Context(), s.Token); err != nil {
				httpx.WriteError(w, http.StatusInternalServerError, err.Error())
				return
			}
			h.Audit(r, "session.revoke", "user", u.ID, u.Username, map[string]any{"prefix": prefix})
			w.WriteHeader(http.StatusNoContent)
			return
		}
	}
	httpx.WriteError(w, http.StatusNotFound, "no session matches that id")
}

func (h *Handler) RevokeOtherSessions(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	current := auth.SessionToken(r)
	n, err := h.Store.DeleteUserSessionsExcept(r.Context(), u.ID, current)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "session.revoke_all_others", "user", u.ID, u.Username, map[string]any{"count": n})
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"revoked": n})
}

func min(a, b int) int {
	if a < b {
		return a
	}
	return b
}

// =============================================================================
// Sessions: list current user's, revoke single, revoke-all-others
// =============================================================================

// Sessions: handlers live in api_round11.go (handleListSessions / handleRevokeSession
// / handleRevokeOtherSessions). R25 added audit logging to all three by chaining
// through h.audit().

// =============================================================================
// Login history
// =============================================================================

func (h *Handler) ListMyLoginHistory(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	limit := httpx.AtoiDefault(r.URL.Query().Get("limit"), 50)
	rows, err := h.Store.ListLoginHistory(r.Context(), u.ID, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if rows == nil {
		rows = []store.LoginHistoryRow{}
	}
	httpx.WriteJSON(w, http.StatusOK, rows)
}
