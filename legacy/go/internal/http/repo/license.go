package repo

import (
	"net/http"

	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// =============================================================================
// License (auto-detected via push hook; this is the read API + a manual refresh)
// =============================================================================

func (h *Handler) GetRepoLicense(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	spdxID, path, err := h.Store.GetRepoLicense(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"spdx": spdxID, "path": path})
}

// /api/repos/{owner}/{name}/license/refresh — force a re-detect (e.g. after editing LICENSE).
func (h *Handler) RefreshRepoLicense(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	spdxID, path, _ := h.DetectLicenseAt(repo, repo.DefaultBranch)
	if err := h.Store.SetRepoLicense(r.Context(), repo.ID, spdxID, path); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"spdx": spdxID, "path": path})
}
