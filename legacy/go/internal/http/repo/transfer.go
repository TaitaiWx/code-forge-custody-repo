package repo

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"path/filepath"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Repo transfer (move to a new namespace) ---

type transferReq struct {
	NewOwner string `json:"new_owner"` // username OR org name
}

func (h *Handler) TransferRepo(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanAdminRepoCtx(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	var req transferReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	uid, oid, kind := h.Store.NamespaceLookup(r.Context(), req.NewOwner)
	if kind == "" {
		httpx.WriteError(w, http.StatusNotFound, "namespace not found")
		return
	}
	var destOwner string
	var newOwnerID int64
	var newOrgID *int64
	switch kind {
	case "user":
		user, err := h.Store.GetActiveUserByID(r.Context(), uid)
		if err != nil {
			httpx.WriteError(w, http.StatusNotFound, "namespace not found")
			return
		}
		destOwner = user.Username
		newOwnerID = uid
	case "org":
		org, err := h.Store.GetOrgByID(r.Context(), oid)
		if err != nil {
			httpx.WriteError(w, http.StatusNotFound, "namespace not found")
			return
		}
		destOwner = org.Name
		// Caller must be a member of the destination org (or site admin).
		if !u.IsAdmin {
			role := h.Store.OrgRoleOf(r.Context(), oid, u.ID)
			if role != store.OrgRoleOwner && role != store.OrgRoleAdmin && role != store.OrgRoleMember {
				httpx.WriteError(w, http.StatusForbidden, "you are not a member of "+destOwner)
				return
			}
		}
		newOwnerID = u.ID
		newOrgID = &oid
	}
	if _, err := h.Store.GetRepo(r.Context(), destOwner, repo.Name); err == nil {
		httpx.WriteError(w, http.StatusConflict, destOwner+" already has a repo named "+repo.Name)
		return
	}
	ctx := r.Context()
	repoLock, err := h.Git.LockMergeQueue(ctx, repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock repository transfer")
		return
	}
	defer repoLock.Close()
	locationLock, err := h.Git.LockRepositoryLocation(ctx, repo.ID, true)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock repository location")
		return
	}
	defer locationLock.Close()
	if pending, err := h.Git.RepositoryTransferPending(repo.ID); err != nil || pending {
		httpx.WriteError(w, http.StatusConflict, "repository transfer requires recovery")
		return
	}
	current, err := h.Store.GetActiveRepoByID(ctx, repo.ID)
	if err != nil || current.OwnerUsername != repo.OwnerUsername || current.Name != repo.Name {
		httpx.WriteError(w, http.StatusConflict, "repository changed; reload and retry")
		return
	}
	repo = current
	if !h.Store.CanAdminRepoCtx(ctx, repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "owner or admin only")
		return
	}
	approvalLock, err := h.LockRepositoryApprovals(ctx, repo.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock organization approval policy")
		return
	}
	if approvalLock != nil {
		defer approvalLock.Close()
	}
	allowed, err := h.canTransferApprovalRules(ctx, repo.OrgID, newOrgID, u)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not check inherited organization approval rules")
		return
	}
	if !allowed {
		httpx.WriteError(w, http.StatusForbidden, "transferring outside an approval policy requires an administrator of the group that set it")
		return
	}
	// Move on-disk path: <reposDir>/<oldNamespace>/<name>.git → <reposDir>/<newNamespace>/<name>.git
	oldPath := h.Git.Path(repo.OwnerUsername, repo.Name)
	newPath := h.Git.Path(destOwner, repo.Name)
	if err := os.MkdirAll(filepath.Dir(newPath), 0o755); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if err := os.Rename(oldPath, newPath); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "rename on-disk repo: "+err.Error())
		return
	}
	if err := h.Store.TransferRepo(r.Context(), repo.ID, newOwnerID, newOrgID); err != nil {
		// Roll back the rename.
		_ = os.Rename(newPath, oldPath)
		if httpx.WriteStorageError(w, err) {
			return
		}
		if errors.Is(err, store.ErrRepoWorkspaceBusy) || errors.Is(err, store.ErrStorageTransferBusy) {
			httpx.WriteError(w, http.StatusConflict, err.Error())
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.GetRepoByID(r.Context(), repo.ID)
	h.Audit(r, "repo.transfer", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"to": destOwner, "kind": kind})
	httpx.WriteJSON(w, http.StatusOK, httpx.ToRepoDTO(out))
}

func (h *Handler) canTransferApprovalRules(ctx context.Context, from, to *int64, actor *store.User) (bool, error) {
	if from == nil || actor.IsAdmin {
		return true, nil
	}
	current, err := h.Store.GroupApprovalRules(ctx, *from)
	if err != nil || len(current) == 0 {
		return err == nil, err
	}
	retained := make(map[int64]bool)
	if to != nil {
		remaining, err := h.Store.GroupApprovalRules(ctx, *to)
		if err != nil {
			return false, err
		}
		for _, rule := range remaining {
			retained[rule.GroupID] = true
		}
	}
	for _, rule := range current {
		if retained[rule.GroupID] {
			continue
		}
		role := h.Store.EffectiveOrgRole(ctx, rule.GroupID, actor.ID)
		if role != store.OrgRoleOwner && role != store.OrgRoleAdmin {
			return false, nil
		}
		retained[rule.GroupID] = true
	}
	return true, nil
}
