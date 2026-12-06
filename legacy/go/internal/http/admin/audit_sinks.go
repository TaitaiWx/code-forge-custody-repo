package admin

import (
	"encoding/json"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// Site-wide 2FA toggle (admin)
// =============================================================================

func (h *Handler) Set2FAGlobal(w http.ResponseWriter, r *http.Request) {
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
// Audit sinks (admin)
// =============================================================================

type auditSinkReq struct {
	Kind    string `json:"kind"`
	Target  string `json:"target"`
	Enabled bool   `json:"enabled"`
	Secret  string `json:"secret"`
	Filter  string `json:"filter"`
}

func (h *Handler) ListAuditSinks(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) CreateAuditSink(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) UpdateAuditSink(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) DeleteAuditSink(w http.ResponseWriter, r *http.Request) {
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
