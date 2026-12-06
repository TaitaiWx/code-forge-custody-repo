package org

import (
	"encoding/json"
	"errors"
	"net/http"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) GetStorageUsage(w http.ResponseWriter, r *http.Request) {
	org, ok := h.loadOrgForAdmin(w, r)
	if !ok {
		return
	}
	usage, err := h.Store.GetOrgStorageUsage(r.Context(), org.ID)
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusNotFound, "storage usage is available on the top-level organization")
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not read storage usage")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, usage)
}

func (h *Handler) UpdateStorageQuota(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	org, ok := h.loadOrgForAdmin(w, r)
	if !ok {
		return
	}
	var req struct {
		QuotaBytes *int64 `json:"quota_bytes"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil || req.QuotaBytes == nil {
		httpx.WriteError(w, http.StatusBadRequest, "quota_bytes is required")
		return
	}
	if err := h.Store.SetOrgStorageQuota(r.Context(), org.ID, *req.QuotaBytes); err != nil {
		switch {
		case errors.Is(err, store.ErrInvalidStorageQuota):
			httpx.WriteError(w, http.StatusBadRequest, err.Error())
		case errors.Is(err, store.ErrNotFound):
			httpx.WriteError(w, http.StatusNotFound, "storage quota is available on the top-level organization")
		default:
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not update storage quota")
		}
		return
	}
	h.Audit(r, "org.storage_quota.update", "org", org.ID, org.Name, map[string]any{"quota_bytes": *req.QuotaBytes})
	w.WriteHeader(http.StatusNoContent)
}
