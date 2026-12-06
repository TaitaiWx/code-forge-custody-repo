package repo

import (
	"encoding/json"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// =============================================================================
// Repo topics
// =============================================================================

func (h *Handler) ListRepoTopics(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	topics, err := h.Store.ListRepoTopics(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if topics == nil {
		topics = []string{}
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"topics": topics})
}

type setTopicsReq struct {
	Topics []string `json:"topics"`
}

func (h *Handler) SetRepoTopics(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	var req setTopicsReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.SetRepoTopics(r.Context(), repo.ID, req.Topics); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	topics, _ := h.Store.ListRepoTopics(r.Context(), repo.ID)
	u := auth.FromContext(r.Context())
	h.Audit(r, "repo.topics.set", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"topics": topics, "actor": u.Username})
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"topics": topics})
}
