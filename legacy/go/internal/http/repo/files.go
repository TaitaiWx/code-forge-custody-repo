package repo

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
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
	if !h.AllowBranchWrite(w, r, repo, req.Branch) {
		return
	}
	if err := h.CheckWebSecretContent(r.Context(), repo.ID, u.Username, req.Content, req.Message); err != nil {
		writeFileUpdateError(w, err)
		return
	}
	publish, _ := h.RepoPublisher(r.Context(), repo.ID, u.Username, nil)
	var previous string
	if h.PushJournal == nil {
		previous, _ = h.Git.BranchCommit(repo.OwnerUsername, repo.Name, req.Branch)
	}
	sha, err := h.Git.FileEdit(repo.OwnerUsername, repo.Name, req.Branch, req.Path, req.Content, u.Username, u.Email, req.Message, publish)
	if err != nil {
		writeFileUpdateError(w, err)
		return
	}
	ref := "refs/heads/" + req.Branch
	if h.PushJournal == nil {
		go h.RunPushHook(context.Background(), repo, map[string]string{ref: previous}, map[string]string{ref: sha}, u.Username)
	}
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
	if !h.AllowBranchWrite(w, r, repo, req.Branch) {
		return
	}
	if err := h.CheckWebSecretContent(r.Context(), repo.ID, u.Username, "", req.Message); err != nil {
		writeFileUpdateError(w, err)
		return
	}
	publish, _ := h.RepoPublisher(r.Context(), repo.ID, u.Username, nil)
	var previous string
	if h.PushJournal == nil {
		previous, _ = h.Git.BranchCommit(repo.OwnerUsername, repo.Name, req.Branch)
	}
	sha, err := h.Git.FileDelete(repo.OwnerUsername, repo.Name, req.Branch, req.Path, u.Username, u.Email, req.Message, publish)
	if err != nil {
		writeFileUpdateError(w, err)
		return
	}
	ref := "refs/heads/" + req.Branch
	if h.PushJournal == nil {
		go h.RunPushHook(context.Background(), repo, map[string]string{ref: previous}, map[string]string{ref: sha}, u.Username)
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"sha": sha, "branch": req.Branch})
}

func writeFileUpdateError(w http.ResponseWriter, err error) {
	if httpx.WriteStorageError(w, err) || httpx.WriteSecretProtectionError(w, err) || httpx.WriteBranchApprovalError(w, err) {
		return
	}
	switch {
	case errors.Is(err, gitsvc.ErrPushJournalUnavailable):
		httpx.WriteError(w, http.StatusServiceUnavailable, gitsvc.ErrPushJournalUnavailable.Error())
	case errors.Is(err, gitsvc.ErrInitialBranchExists):
		httpx.WriteError(w, http.StatusConflict, "repo is not empty")
	case errors.Is(err, gitsvc.ErrRefChanged):
		httpx.WriteError(w, http.StatusConflict, gitsvc.ErrRefChanged.Error())
	default:
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
	}
}
