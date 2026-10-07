package http

import (
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// ---------- User search (autocomplete for reviewers / collaborators) ----------

type userSearchHit struct {
	Username string `json:"username"`
	Email    string `json:"email"`
	IsAdmin  bool   `json:"is_admin"`
}

func (h *Handler) handleUserSearch(w http.ResponseWriter, r *http.Request) {
	q := strings.TrimSpace(r.URL.Query().Get("q"))
	if q == "" {
		httpx.WriteJSON(w, http.StatusOK, []userSearchHit{})
		return
	}
	users, err := h.Store.SearchUsers(r.Context(), q, 10)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]userSearchHit, 0, len(users))
	for _, u := range users {
		out = append(out, userSearchHit{Username: u.Username, Email: u.Email, IsAdmin: u.IsAdmin})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}
