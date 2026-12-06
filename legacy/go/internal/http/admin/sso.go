package admin

import (
	"encoding/json"
	"errors"
	"net/http"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) ListSSOProviders(w http.ResponseWriter, r *http.Request) {
	providers, err := h.SSOProviderList(r.Context(), "")
	if err != nil {
		httpx.WriteSSOError(w, err)
		return
	}
	httpx.WriteJSON(w, http.StatusOK, providers)
}

type createSSOProviderReq struct {
	Kind        string         `json:"kind"`
	Name        string         `json:"name"`
	DisplayName string         `json:"display_name"`
	Config      map[string]any `json:"config"`
}

func (h *Handler) CreateSSOProvider(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	var req createSSOProviderReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Kind = strings.ToLower(strings.TrimSpace(req.Kind))
	req.Name = strings.TrimSpace(req.Name)
	if req.Kind != "oidc" && req.Kind != "saml" {
		httpx.WriteError(w, http.StatusBadRequest, "kind must be 'oidc' or 'saml'")
		return
	}
	if !validProviderName(req.Name) {
		httpx.WriteError(w, http.StatusBadRequest, "name must match [a-z0-9_-]+ (1-32 chars)")
		return
	}
	if h.SSOPinned(req.Kind, req.Name) {
		httpx.WriteError(w, http.StatusConflict, "name reserved by env config (FORGED_"+strings.ToUpper(req.Kind)+"_PROVIDERS); pick a different name or remove the env var")
		return
	}

	provider := store.SSOProvider{
		Kind:        req.Kind,
		Name:        req.Name,
		DisplayName: req.DisplayName,
		Config:      req.Config,
	}
	if _, err := h.BuildSSOProvider(r.Context(), provider); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	id, err := h.Store.CreateSSOProvider(r.Context(), provider, h.SecretKey)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "sso.provider.upsert", "system", 0, req.Kind+":"+req.Name, map[string]any{"id": id})
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id, "kind": req.Kind, "name": req.Name})
}

func (h *Handler) DeleteSSOProvider(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil || !u.IsAdmin {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	kind := strings.ToLower(chi.URLParam(r, "kind"))
	name := chi.URLParam(r, "name")
	if kind != "oidc" && kind != "saml" {
		httpx.WriteError(w, http.StatusBadRequest, "kind must be 'oidc' or 'saml'")
		return
	}
	if h.SSOPinned(kind, name) {
		httpx.WriteError(w, http.StatusConflict, "provider is defined by env config; remove FORGED_"+strings.ToUpper(kind)+"_PROVIDERS instead")
		return
	}
	if err := h.Store.DeleteSSOProvider(r.Context(), kind, name); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "sso.provider.delete", "system", 0, kind+":"+name, nil)
	w.WriteHeader(http.StatusNoContent)
}

func validProviderName(s string) bool {
	if s == "" || len(s) > 32 {
		return false
	}
	for _, c := range s {
		switch {
		case c >= 'a' && c <= 'z':
		case c >= '0' && c <= '9':
		case c == '-' || c == '_':
		default:
			return false
		}
	}
	return true
}
