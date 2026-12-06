package org

import (
	"encoding/json"
	"errors"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) GroupSecretProtection(w http.ResponseWriter, r *http.Request) {
	path := r.URL.Query().Get("path")
	if path == "" {
		httpx.WriteError(w, http.StatusBadRequest, "path query parameter required")
		return
	}
	ctx := r.Context()
	group, err := h.Store.ResolveOrgByPath(ctx, path)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not load group")
		return
	}
	if group == nil {
		httpx.WriteError(w, http.StatusNotFound, "group not found")
		return
	}
	actor := auth.FromContext(ctx)
	role := h.Store.EffectiveOrgRole(ctx, group.ID, actor.ID)
	editable := actor.IsAdmin || role == store.OrgRoleOwner || role == store.OrgRoleAdmin
	if !editable && (role == "" || r.Method == http.MethodPut) {
		httpx.WriteError(w, http.StatusForbidden, "group permission required")
		return
	}
	if r.Method == http.MethodPut {
		var request struct {
			Mode store.SecretProtectionMode `json:"mode"`
		}
		if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4096)).Decode(&request); err != nil {
			httpx.WriteError(w, http.StatusBadRequest, "invalid secret protection settings")
			return
		}
		lock := h.lockGroupApprovalEdit(w, r, group.ID)
		if lock == nil {
			return
		}
		defer lock.Close()
		actor, err = h.Store.GetActiveUserByID(ctx, actor.ID)
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusForbidden, "group permission required")
			return
		}
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not verify group permissions")
			return
		}
		role = h.Store.EffectiveOrgRole(ctx, group.ID, actor.ID)
		editable = actor.IsAdmin || role == store.OrgRoleOwner || role == store.OrgRoleAdmin
		if !editable {
			httpx.WriteError(w, http.StatusForbidden, "group permission required")
			return
		}
		if err := h.Store.SetGroupSecretProtection(ctx, group.ID, request.Mode); err != nil {
			if errors.Is(err, store.ErrSecretProtectionMode) {
				httpx.WriteError(w, http.StatusBadRequest, err.Error())
			} else {
				httpx.WriteError(w, http.StatusServiceUnavailable, "could not update secret protection")
			}
			return
		}
		h.Audit(r, "org.secret_protection.configure", "org", group.ID, group.Name, map[string]any{"mode": request.Mode})
	}
	policy, err := h.Store.GroupSecretProtectionPolicy(ctx, group.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not load secret protection")
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, http.StatusOK, struct {
		store.SecretProtectionPolicy
		Editable bool `json:"editable"`
	}{policy, editable})
}
