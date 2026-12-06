package admin

import (
	"encoding/json"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// ---------- Site settings GET (public, surfaces allow_registration to login page) ----------

func (h *Handler) PublicSiteSettings(w http.ResponseWriter, r *http.Request) {
	ss, err := h.Store.GetSiteSettings(r.Context())
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Only publish the fields the login/register pages need.
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"site_name":          ss.SiteName,
		"allow_registration": ss.AllowRegistration,
	})
}

// ---------- Site settings PATCH (admin) ----------

type siteSettingsReq struct {
	SiteName           *string `json:"site_name,omitempty"`
	AllowRegistration  *bool   `json:"allow_registration,omitempty"`
	DefaultRepoPrivate *bool   `json:"default_repo_private,omitempty"`
}

func (h *Handler) AdminSiteSettings(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	if r.Method == http.MethodGet {
		ss, err := h.Store.GetSiteSettings(r.Context())
		if err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, err.Error())
			return
		}
		httpx.WriteJSON(w, http.StatusOK, ss)
		return
	}
	var req siteSettingsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.SiteName != nil {
		_ = h.Store.SetSiteName(r.Context(), strings.TrimSpace(*req.SiteName))
	}
	if req.AllowRegistration != nil {
		_ = h.Store.SetAllowRegistration(r.Context(), *req.AllowRegistration)
	}
	if req.DefaultRepoPrivate != nil {
		_ = h.Store.SetDefaultRepoPrivate(r.Context(), *req.DefaultRepoPrivate)
	}
	ss, _ := h.Store.GetSiteSettings(r.Context())
	httpx.WriteJSON(w, http.StatusOK, ss)
}
