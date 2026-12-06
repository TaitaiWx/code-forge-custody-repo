package org

import (
	"encoding/json"
	"errors"
	"net/http"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) GetCICapacity(w http.ResponseWriter, r *http.Request) {
	org, ok := h.loadOrgForAdmin(w, r)
	if !ok {
		return
	}
	capacity, err := h.Store.GetOrgCICapacity(r.Context(), org.ID)
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusNotFound, "CI capacity is available on the top-level organization")
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not read CI capacity")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, capacity)
}

func (h *Handler) UpdateCICapacity(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	org, ok := h.loadOrgForAdmin(w, r)
	if !ok {
		return
	}
	var limits store.CIWorkspaceLimits
	if err := json.NewDecoder(r.Body).Decode(&limits); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid CI limits")
		return
	}
	if err := h.Store.SetOrgCICapacity(r.Context(), org.ID, limits); err != nil {
		switch {
		case errors.Is(err, store.ErrInvalidCIWorkspaceLimits):
			httpx.WriteError(w, http.StatusBadRequest, err.Error())
		case errors.Is(err, store.ErrNotFound):
			httpx.WriteError(w, http.StatusNotFound, "CI capacity is available on the top-level organization")
		default:
			httpx.WriteError(w, http.StatusInternalServerError, "could not update CI capacity")
		}
		return
	}
	h.Audit(r, "org.ci_capacity.update", "org", org.ID, org.Name, map[string]any{
		"pipeline_limit": limits.PipelineLimit, "runner_job_limit": limits.RunnerJobLimit,
	})
	w.WriteHeader(http.StatusNoContent)
}
