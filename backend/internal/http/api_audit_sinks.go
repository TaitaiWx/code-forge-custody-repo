package http

import (
	"encoding/json"
	"net/http"
	"strconv"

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
// Site-wide 2FA toggle (admin)
// =============================================================================

func (h *Handler) handleSet2FAGlobal(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	var req struct {
		Require2FA bool `json:"require_2fa"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetRequire2FAGlobal(r.Context(), req.Require2FA); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "site.require_2fa.set", "site", 0, "", map[string]any{"value": req.Require2FA})
	w.WriteHeader(http.StatusNoContent)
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

// =============================================================================
// Audit sinks (admin)
// =============================================================================

type auditSinkReq struct {
	Kind    string `json:"kind"`
	Target  string `json:"target"`
	Enabled bool   `json:"enabled"`
	Secret  string `json:"secret"`
	Filter  string `json:"filter"`
}

func (h *Handler) handleListAuditSinks(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	sinks, err := h.Store.ListAuditSinks(r.Context())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if sinks == nil {
		sinks = []store.AuditSink{}
	}
	httpx.WriteJSON(w, http.StatusOK, sinks)
}

func (h *Handler) handleCreateAuditSink(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	var req auditSinkReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	switch req.Kind {
	case "file", "syslog", "webhook":
	default:
		httpx.WriteError(w, http.StatusBadRequest, "kind must be file/syslog/webhook")
		return
	}
	id, err := h.Store.CreateAuditSink(r.Context(), store.AuditSink{
		Kind: req.Kind, Target: req.Target, Enabled: req.Enabled,
		Secret: req.Secret, Filter: req.Filter,
	})
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "audit_sink.create", "audit_sink", id, req.Kind+":"+req.Target, nil)
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) handleUpdateAuditSink(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	var req auditSinkReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.UpdateAuditSink(r.Context(), store.AuditSink{
		ID: id, Kind: req.Kind, Target: req.Target, Enabled: req.Enabled,
		Secret: req.Secret, Filter: req.Filter,
	}); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "audit_sink.update", "audit_sink", id, req.Kind+":"+req.Target, nil)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleDeleteAuditSink(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	if err := h.Store.DeleteAuditSink(r.Context(), id); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "audit_sink.delete", "audit_sink", id, "", nil)
	w.WriteHeader(http.StatusNoContent)
}
