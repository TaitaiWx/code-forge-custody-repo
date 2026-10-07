package http

import (
	"encoding/json"
	"net/http"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// Org policies
// =============================================================================

// GET /api/orgs/{name}/policy — owner/member can read; only owner can write.
func (h *Handler) handleGetOrgPolicy(w http.ResponseWriter, r *http.Request) {
	org, ok := h.loadOrgForPolicy(w, r, false)
	if !ok {
		return
	}
	p, err := h.Store.GetOrgPolicy(r.Context(), org.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, p)
}

func (h *Handler) handleUpdateOrgPolicy(w http.ResponseWriter, r *http.Request) {
	org, ok := h.loadOrgForPolicy(w, r, true)
	if !ok {
		return
	}
	var p store.OrgPolicy
	if err := json.NewDecoder(r.Body).Decode(&p); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	p.OrgID = org.ID
	if err := h.Store.UpdateOrgPolicy(r.Context(), p); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "org.policy.update", "org", org.ID, org.Name, map[string]any{
		"require_2fa": p.Require2FA, "require_sso": p.RequireSSO,
		"allow_public_repos": p.AllowPublicRepos, "allow_repo_creation": p.AllowRepoCreation,
		"default_repo_visibility": p.DefaultRepoVisibility, "allow_outside_collabs": p.AllowOutsideCollabs,
	})
	w.WriteHeader(http.StatusNoContent)
}

// loadOrgForPolicy fetches an org and verifies the caller is at least a member
// (or owner if requireOwner). Returns nil + writes error on failure.
func (h *Handler) loadOrgForPolicy(w http.ResponseWriter, r *http.Request, requireOwner bool) (*store.Org, bool) {
	name := chi.URLParam(r, "name")
	org, err := h.Store.GetOrgByName(r.Context(), name)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "org not found")
		return nil, false
	}
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return nil, false
	}
	if u.IsAdmin {
		return org, true
	}
	role := h.Store.OrgRoleOf(r.Context(), org.ID, u.ID)
	if role == "" {
		httpx.WriteError(w, http.StatusForbidden, "not a member")
		return nil, false
	}
	if requireOwner && role != "owner" {
		httpx.WriteError(w, http.StatusForbidden, "owner only")
		return nil, false
	}
	return org, true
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

func (h *Handler) handleListMyLoginHistory(w http.ResponseWriter, r *http.Request) {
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
