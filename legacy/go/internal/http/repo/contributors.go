package repo

import (
	"net/http"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// Contributors
// =============================================================================

func (h *Handler) ListContributors(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	limit := httpx.AtoiDefault(r.URL.Query().Get("limit"), 100)
	out, err := h.Store.ListContributors(r.Context(), repo.ID, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if out == nil {
		out = []store.Contributor{}
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// /api/repos/{owner}/{name}/contributors/refresh — re-aggregate from git log.
func (h *Handler) RefreshContributors(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	if err := h.RefreshContributorsForRepo(r, repo); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.ListContributors(r.Context(), repo.ID, 200)
	httpx.WriteJSON(w, http.StatusOK, out)
}
