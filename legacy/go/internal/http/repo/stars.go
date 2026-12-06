package repo

import (
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- Stars + Activity ---

func (h *Handler) StarStatus(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	uid := int64(0)
	if u != nil {
		uid = u.ID
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"starred": h.Store.IsStarred(r.Context(), uid, repo.ID),
		"count":   h.Store.StarCount(r.Context(), repo.ID),
	})
}

func (h *Handler) Star(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.Store.Star(r.Context(), u.ID, repo.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"starred": true, "count": h.Store.StarCount(r.Context(), repo.ID)})
}

func (h *Handler) Unstar(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if err := h.Store.Unstar(r.Context(), u.ID, repo.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"starred": false, "count": h.Store.StarCount(r.Context(), repo.ID)})
}
