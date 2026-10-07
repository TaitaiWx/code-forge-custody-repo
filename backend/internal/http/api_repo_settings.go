package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- repo settings (owner/admin only) ---

type updateRepoReq struct {
	Description   string `json:"description"`
	IsPrivate     bool   `json:"is_private"`
	DefaultBranch string `json:"default_branch"`
}

func (h *Handler) handleUpdateRepo(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	var req updateRepoReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.DefaultBranch == "" {
		req.DefaultBranch = repo.DefaultBranch
	}
	if err := h.store.UpdateRepo(r.Context(), repo.ID, req.Description, req.IsPrivate, req.DefaultBranch); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.store.GetRepo(r.Context(), repo.OwnerUsername, repo.Name)
	writeJSON(w, http.StatusOK, toRepoDTO(out))
}

// handleDeleteRepo soft-deletes the repo (Round 24). The trash worker
// hard-deletes it (DB row + on-disk repo) after FORGED_TRASH_RETAIN_DAYS.
// Use ?hard=1 to skip the trash and delete immediately (admin-only,
// requires confirmation in the UI).
func (h *Handler) handleDeleteRepo(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	hard := r.URL.Query().Get("hard") == "1"
	if hard {
		if !u.IsAdmin {
			writeError(w, http.StatusForbidden, "?hard=1 requires admin")
			return
		}
		if err := h.store.DeleteRepo(r.Context(), repo.ID); err != nil {
			writeError(w, http.StatusInternalServerError, err.Error())
			return
		}
		_ = os.RemoveAll(h.git.Path(repo.OwnerUsername, repo.Name))
		h.audit(r, "repo.delete.hard", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name, nil)
		w.WriteHeader(http.StatusNoContent)
		return
	}
	if err := h.store.SoftDeleteRepo(r.Context(), repo.ID); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.audit(r, "repo.delete.soft", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name, nil)
	w.WriteHeader(http.StatusNoContent)
}

// --- collaborators ---

type collaboratorDTO struct {
	UserID   int64  `json:"user_id"`
	Username string `json:"username"`
	Perm     string `json:"perm"`
}

func (h *Handler) handleListCollaborators(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	cs, err := h.store.ListCollaborators(r.Context(), repo.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]collaboratorDTO, 0, len(cs))
	for _, c := range cs {
		out = append(out, collaboratorDTO{UserID: c.UserID, Username: c.Username, Perm: c.Perm})
	}
	writeJSON(w, http.StatusOK, out)
}

// addCollabReq accepts the permission via any of `perm`, `permission`
// (GitHub-compat), or `role` (common alias). Unknown values are rejected
// rather than silently coerced — a typo'd "read" must NOT become "write".
type addCollabReq struct {
	Username   string `json:"username"`
	Perm       string `json:"perm"`
	Permission string `json:"permission"`
	Role       string `json:"role"`
}

func (r *addCollabReq) effectivePerm() (string, bool) {
	raw := strings.TrimSpace(strings.ToLower(r.Perm))
	if raw == "" {
		raw = strings.TrimSpace(strings.ToLower(r.Permission))
	}
	if raw == "" {
		raw = strings.TrimSpace(strings.ToLower(r.Role))
	}
	switch raw {
	case "":
		return "write", true // historical default for back-compat callers
	case "read", "reader", "pull", "viewer":
		return "read", true
	case "write", "writer", "push", "developer", "triage":
		return "write", true
	case "admin", "maintain", "maintainer":
		return "admin", true
	}
	return "", false
}

func (h *Handler) handleAddCollaborator(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	me := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, me.ID, me.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	var req addCollabReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	user, err := h.store.GetUserByUsername(r.Context(), strings.TrimSpace(req.Username))
	if err != nil {
		writeError(w, http.StatusNotFound, "user not found")
		return
	}
	if user.ID == repo.OwnerID {
		writeError(w, http.StatusBadRequest, "owner is implicit")
		return
	}
	perm, ok := req.effectivePerm()
	if !ok {
		writeError(w, http.StatusBadRequest, "invalid permission: must be 'read', 'write', or 'admin'")
		return
	}
	if err := h.store.AddCollaborator(r.Context(), repo.ID, user.ID, perm); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, collaboratorDTO{UserID: user.ID, Username: user.Username, Perm: perm})
}

func (h *Handler) handleRemoveCollaborator(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	me := auth.FromContext(r.Context())
	if !h.store.CanAdminRepo(repo, me.ID, me.IsAdmin) {
		writeError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	uid, err := strconv.ParseInt(chi.URLParam(r, "user_id"), 10, 64)
	if err != nil {
		writeError(w, http.StatusBadRequest, "invalid user_id")
		return
	}
	if err := h.store.RemoveCollaborator(r.Context(), repo.ID, uid); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not a collaborator")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// --- commit detail ---

func (h *Handler) handleCommitDetail(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	hash := chi.URLParam(r, "hash")
	detail, err := h.git.CommitDiff(repo.OwnerUsername, repo.Name, hash)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			writeError(w, http.StatusNotFound, "commit not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, detail)
}

func (h *Handler) handleCompare(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	base := r.URL.Query().Get("base")
	head := r.URL.Query().Get("head")
	if base == "" || head == "" {
		writeError(w, http.StatusBadRequest, "base and head query params required")
		return
	}
	cd, err := h.git.Compare(repo.OwnerUsername, repo.Name, base, head)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, cd)
}
