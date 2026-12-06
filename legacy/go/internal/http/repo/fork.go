package repo

import (
	"encoding/json"
	"errors"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Fork ---

type forkReq struct {
	Name string `json:"name"` // optional rename; defaults to source name
}

func (h *Handler) Fork(w http.ResponseWriter, r *http.Request) {
	src, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if src.IsPersonalOwner(u.ID) {
		httpx.WriteError(w, http.StatusBadRequest, "cannot fork your own repo into the same namespace")
		return
	}
	var req forkReq
	_ = json.NewDecoder(r.Body).Decode(&req)
	name := strings.TrimSpace(req.Name)
	if name == "" {
		name = src.Name
	}
	if !httpx.ValidRepoName(name) {
		httpx.WriteError(w, http.StatusBadRequest, "invalid name")
		return
	}
	// Make sure user doesn't already have a repo with that name.
	if _, err := h.Store.GetRepo(r.Context(), u.Username, name); err == nil {
		httpx.WriteError(w, http.StatusConflict, "you already have a repo with that name")
		return
	}
	// Create DB row first so we have an ID for the on-disk path lookup.
	id, err := h.Store.CreateForkRow(r.Context(), src.ID, u.ID, name, src.Description, src.IsPrivate, src.DefaultBranch)
	if err != nil {
		if errors.Is(err, store.ErrRepoNameTaken) {
			httpx.WriteError(w, http.StatusConflict, err.Error())
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, "create fork row: "+err.Error())
		return
	}
	if _, err := h.Git.CloneBareTo(src.OwnerUsername, src.Name, u.Username, name); err != nil {
		_ = h.Store.DeleteRepo(r.Context(), id)
		httpx.WriteError(w, http.StatusInternalServerError, "clone: "+err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), id, u.ID, "repo.forked", map[string]any{
		"parent": map[string]any{"owner": src.OwnerUsername, "name": src.Name},
	})
	out, _ := h.Store.GetRepoByID(r.Context(), id)
	httpx.WriteJSON(w, http.StatusCreated, httpx.ToRepoDTO(out))
}
