package repo

import (
	"context"
	"encoding/json"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- Web file edit (create/update) ---

type fileEditReq struct {
	Branch  string `json:"branch"`
	Path    string `json:"path"`
	Content string `json:"content"`
	Message string `json:"message"`
}

func (h *Handler) FileEdit(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	if repo.IsArchived {
		httpx.WriteError(w, http.StatusForbidden, "repo is archived")
		return
	}
	var req fileEditReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Branch == "" {
		req.Branch = repo.DefaultBranch
	}
	sha, err := h.Git.FileEdit(repo.OwnerUsername, repo.Name, req.Branch, req.Path, req.Content, u.Username, u.Email, req.Message)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	// Trigger same post-push pipeline as a regular git push.
	go func() {
		before := map[string]string{"refs/heads/" + req.Branch: "(via web edit)"}
		after, _ := h.Git.Snapshot(repo.OwnerUsername, repo.Name)
		_ = before // we only care about firing the hook for this branch
		h.RunPushHook(context.Background(), repo, map[string]string{}, after, u.Username)
	}()
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"sha": sha, "branch": req.Branch})
}

type fileDeleteReq struct {
	Branch  string `json:"branch"`
	Path    string `json:"path"`
	Message string `json:"message"`
}

func (h *Handler) FileDelete(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	if repo.IsArchived {
		httpx.WriteError(w, http.StatusForbidden, "repo is archived")
		return
	}
	var req fileDeleteReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Branch == "" {
		req.Branch = repo.DefaultBranch
	}
	sha, err := h.Git.FileDelete(repo.OwnerUsername, repo.Name, req.Branch, req.Path, u.Username, u.Email, req.Message)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"sha": sha, "branch": req.Branch})
}
