package repo

import (
	"net/http"
	"strconv"

	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) RepoActivity(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	acts, err := h.Store.ListRepoActivity(r.Context(), repo.ID, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, formatActivities(acts))
}

// formatActivities is the package-level alias kept for callers that don't have a Handler.
// Same behavior but without the repo backfill.
func formatActivities(acts []*store.Activity) []map[string]any {
	out := make([]map[string]any, 0, len(acts))
	for _, a := range acts {
		out = append(out, map[string]any{
			"id":         a.ID,
			"actor":      a.ActorName,
			"kind":       a.Kind,
			"payload":    a.Payload,
			"created_at": a.CreatedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	return out
}
