package pipeline

import (
	"encoding/json"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- Workflow dispatch (manual trigger) ---

type dispatchReq struct {
	Branch string `json:"branch"`
}

func (h *Handler) WorkflowDispatch(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	var req dispatchReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	branch := strings.TrimSpace(req.Branch)
	if branch == "" {
		branch = repo.DefaultBranch
	}
	// Resolve branch -> commit SHA
	branches, _ := h.Git.Branches(repo.OwnerUsername, repo.Name)
	var sha string
	for _, b := range branches {
		if b.Name == branch {
			sha = b.Commit
			break
		}
	}
	if sha == "" {
		httpx.WriteError(w, http.StatusNotFound, "branch not found")
		return
	}
	pid, err := h.CI.TriggerManual(r.Context(), repo, "refs/heads/"+branch, sha, u.Username)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	if pid == 0 {
		httpx.WriteError(w, http.StatusNotFound, "no workflow file found at this commit")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"pipeline_id": pid})
}
