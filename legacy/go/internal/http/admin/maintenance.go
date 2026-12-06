package admin

import (
	"encoding/json"
	"net/http"

	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- Maintenance mode ---

type maintReq struct {
	Enabled bool   `json:"enabled"`
	Message string `json:"message"`
}

func (h *Handler) Maintenance(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if r.Method == http.MethodGet {
		ss, _ := h.Store.GetSiteSettings(r.Context())
		httpx.WriteJSON(w, http.StatusOK, map[string]any{"enabled": ss.Maintenance, "message": ss.MaintenanceMsg})
		return
	}
	var req maintReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetMaintenance(r.Context(), req.Enabled, req.Message); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"enabled": req.Enabled, "message": req.Message})
}
