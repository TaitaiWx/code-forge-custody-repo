package repo

import (
	"encoding/json"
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
	// Block name collision in the destination.
	destOwner := req.NewOwner
	if _, err := h.Store.GetRepo(r.Context(), destOwner, repo.Name); err == nil {
		httpx.WriteError(w, http.StatusConflict, destOwner+" already has a repo named "+repo.Name)
		return
	}
	var newOwnerID int64
	var newOrgID *int64
	switch kind {
	case "user":
		newOwnerID = uid
	case "org":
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
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.GetRepoByID(r.Context(), repo.ID)
	h.Audit(r, "repo.transfer", "repo", repo.ID, repo.OwnerUsername+"/"+repo.Name,
		map[string]any{"to": destOwner, "kind": kind})
	httpx.WriteJSON(w, http.StatusOK, httpx.ToRepoDTO(out))
}
