package repo

import (
	"context"
	"encoding/json"
	"errors"
	"log/slog"
	"net/http"
	"os"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Archive toggle ---

type archiveReq struct {
	Archived bool `json:"archived"`
}

func (h *Handler) Archive(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "admin only")
		return
	}
	var req archiveReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	location, _ := h.lockSettingsRepoLocation(w, r, repo, true)
	if location == nil {
		return
	}
	defer location.Close()
	if err := h.Store.SetArchived(r.Context(), repo.ID, req.Archived); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.GetRepoByID(r.Context(), repo.ID)
	httpx.WriteJSON(w, http.StatusOK, httpx.ToRepoDTO(out))
}

// --- repo settings (owner/admin only) ---

type updateRepoReq struct {
	Description   string `json:"description"`
	IsPrivate     bool   `json:"is_private"`
	DefaultBranch string `json:"default_branch"`
}

func (h *Handler) UpdateRepo(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	var req updateRepoReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	ctx := r.Context()
	repoLock, err := h.Git.LockMergeQueue(ctx, repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock repository settings")
		return
	}
	defer repoLock.Close()
	current, err := h.Store.GetActiveRepoByID(ctx, repo.ID)
	if err != nil || current.OwnerUsername != repo.OwnerUsername || current.Name != repo.Name {
		httpx.WriteError(w, http.StatusConflict, "repository settings changed; reload and retry")
		return
	}
	repo = current
	if req.DefaultBranch == "" {
		req.DefaultBranch = repo.DefaultBranch
	}
	if repo.OrgID != nil && req.DefaultBranch != repo.DefaultBranch {
		approvalLock, err := h.LockRepositoryApprovals(ctx, repo.ID)
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock organization approval policy")
			return
		}
		if approvalLock != nil {
			defer approvalLock.Close()
		}
		governed, err := h.Store.RepoHasGroupApprovalRules(ctx, repo.ID, true)
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not verify the default branch policy")
			return
		}
		if governed {
			httpx.WriteError(w, http.StatusConflict, "the default branch is governed by an organization approval rule")
			return
		}
	}
	if err := h.Store.UpdateRepo(r.Context(), repo.ID, req.Description, req.IsPrivate, req.DefaultBranch); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.GetRepo(r.Context(), repo.OwnerUsername, repo.Name)
	httpx.WriteJSON(w, http.StatusOK, httpx.ToRepoDTO(out))
}

// DeleteRepo soft-deletes the repo (Round 24). The trash worker
// hard-deletes it (DB row + on-disk repo) after FORGED_TRASH_RETAIN_DAYS.
// Use ?hard=1 to skip the trash and delete immediately (admin-only,
// requires confirmation in the UI).
func (h *Handler) DeleteRepo(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	hard := r.URL.Query().Get("hard") == "1"
	if hard && !u.IsAdmin {
		httpx.WriteError(w, http.StatusForbidden, "?hard=1 requires admin")
		return
	}
	if hard {
		ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
		queue, err := h.Git.LockMergeQueue(ctx, repo.ID)
		cancel()
		if err != nil {
			httpx.WriteError(w, http.StatusConflict, "repository queue is busy; retry shortly")
			return
		}
		defer queue.Close()
	}
	location, _ := h.lockSettingsRepoLocation(w, r, repo, true)
	if location == nil {
		return
	}
	defer location.Close()
	if pending, err := h.Git.RepositoryTransferPending(repo.ID); err != nil || pending {
		httpx.WriteError(w, http.StatusConflict, "repository transfer requires recovery")
		return
	}
	if hard {
		var parked string
		deleted, err := h.Store.DeleteRepositoryWithFiles(r.Context(), repo.ID, repo.OwnerUsername, repo.Name, nil, func(includeWiki bool) error {
			var parkErr error
			parked, parkErr = h.Git.ParkRepository(repo.OwnerUsername, repo.Name, repo.ID, includeWiki)
			return parkErr
		})
		if err != nil {
			slog.Error("repository deletion failed", "id", repo.ID, "parked", parked, "error", err)
			httpx.WriteError(w, http.StatusServiceUnavailable, "could not delete repository")
			return
		}
		if !deleted {
			httpx.WriteError(w, http.StatusConflict, "repository changed; reload and retry")
			return
		}
		if parked != "" {
			if err := os.RemoveAll(parked); err != nil {
				slog.Warn("repository deletion cleanup failed", "id", repo.ID, "parked", parked, "error", err)
			}
		}
		h.Audit(r, "repo.delete.hard", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name, nil)
		w.WriteHeader(http.StatusNoContent)
		return
	}
	if err := h.Store.SoftDeleteRepo(r.Context(), repo.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "repo.delete.soft", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name, nil)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) lockSettingsRepoLocation(w http.ResponseWriter, r *http.Request, repo *store.Repo, exclusive bool) (*os.File, *store.Repo) {
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	lock, err := h.Git.LockRepositoryLocation(ctx, repo.ID, exclusive)
	if err != nil {
		httpx.WriteError(w, http.StatusConflict, "repository location is busy; retry shortly")
		return nil, nil
	}
	current, err := h.Store.GetActiveRepoByID(ctx, repo.ID)
	actor := auth.FromContext(ctx)
	if err != nil || current.OwnerUsername != repo.OwnerUsername || current.Name != repo.Name ||
		!h.Store.CanAdminRepoCtx(ctx, current, actor.ID, actor.IsAdmin) {
		_ = lock.Close()
		httpx.WriteError(w, http.StatusConflict, "repository ownership or access changed; reload and retry")
		return nil, nil
	}
	return lock, current
}

// --- collaborators ---

type collaboratorDTO struct {
	UserID   int64  `json:"user_id"`
	Username string `json:"username"`
	Perm     string `json:"perm"`
}

func (h *Handler) ListCollaborators(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	cs, err := h.Store.ListCollaborators(r.Context(), repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]collaboratorDTO, 0, len(cs))
	for _, c := range cs {
		out = append(out, collaboratorDTO{UserID: c.UserID, Username: c.Username, Perm: c.Perm})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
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

func (h *Handler) AddCollaborator(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	me := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, me.ID, me.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	var req addCollabReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	user, err := h.Store.GetUserByUsername(r.Context(), strings.TrimSpace(req.Username))
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	if repo.IsPersonalOwner(user.ID) {
		httpx.WriteError(w, http.StatusBadRequest, "owner is implicit")
		return
	}
	perm, ok := req.effectivePerm()
	if !ok {
		httpx.WriteError(w, http.StatusBadRequest, "invalid permission: must be 'read', 'write', or 'admin'")
		return
	}
	lock := h.lockCollaboratorChange(w, r, repo, me)
	if lock == nil {
		return
	}
	defer lock.Close()
	if err := h.Store.AddCollaborator(r.Context(), repo.ID, user.ID, perm); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, collaboratorDTO{UserID: user.ID, Username: user.Username, Perm: perm})
}

func (h *Handler) RemoveCollaborator(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	me := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, me.ID, me.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	uid, err := strconv.ParseInt(chi.URLParam(r, "user_id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid user_id")
		return
	}
	lock := h.lockCollaboratorChange(w, r, repo, me)
	if lock == nil {
		return
	}
	defer lock.Close()
	if err := h.Store.RemoveCollaborator(r.Context(), repo.ID, uid); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not a collaborator")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) lockCollaboratorChange(w http.ResponseWriter, r *http.Request, repo *store.Repo, actor *store.User) *os.File {
	ctx := r.Context()
	lock, err := h.Git.LockMergeQueue(ctx, repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock repository access")
		return nil
	}
	current, err := h.Store.GetActiveRepoByID(ctx, repo.ID)
	if err != nil || current.OwnerUsername != repo.OwnerUsername || current.Name != repo.Name {
		_ = lock.Close()
		httpx.WriteError(w, http.StatusConflict, "repository changed; reload and retry")
		return nil
	}
	if !h.Store.CanAdminRepoCtx(ctx, current, actor.ID, actor.IsAdmin) {
		_ = lock.Close()
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return nil
	}
	return lock
}

// --- commit detail ---

func (h *Handler) CommitDetail(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	hash := chi.URLParam(r, "hash")
	detail, err := h.Git.CommitDiff(repo.OwnerUsername, repo.Name, hash)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "commit not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, detail)
}

func (h *Handler) Compare(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	base := r.URL.Query().Get("base")
	head := r.URL.Query().Get("head")
	if base == "" || head == "" {
		httpx.WriteError(w, http.StatusBadRequest, "base and head query params required")
		return
	}
	cd, err := h.Git.Compare(repo.OwnerUsername, repo.Name, base, head)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, cd)
}
