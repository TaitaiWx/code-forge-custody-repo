package explore

import (
	"net/http"
	"strconv"

	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- Discover (public repos sorted by stars/recency) ---

type discoverDTO struct {
	Owner       string   `json:"owner"`
	Name        string   `json:"name"`
	Description string   `json:"description"`
	Stars       int      `json:"stars"`
	UpdatedAt   string   `json:"updated_at"`
	Topics      []string `json:"topics,omitempty"`
	License     string   `json:"license,omitempty"`
}

func (h *Handler) Discover(w http.ResponseWriter, r *http.Request) {
	sortBy := r.URL.Query().Get("sort") // "stars" | "recent"
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	repos, err := h.Store.DiscoverPublicRepos(r.Context(), sortBy, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]discoverDTO, 0, len(repos))
	for _, dr := range repos {
		topics, _ := h.Store.ListRepoTopics(r.Context(), dr.Repo.ID)
		spdx, _, _ := h.Store.GetRepoLicense(r.Context(), dr.Repo.ID)
		out = append(out, discoverDTO{
			Owner: dr.Repo.OwnerUsername, Name: dr.Repo.Name, Description: dr.Repo.Description,
			Stars: dr.StarCount, UpdatedAt: dr.Repo.UpdatedAt.Format("2006-01-02T15:04:05Z"),
			Topics: topics, License: spdx,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}
