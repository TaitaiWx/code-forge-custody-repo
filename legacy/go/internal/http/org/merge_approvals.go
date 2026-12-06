package org

import (
	"context"
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"time"

	"github.com/go-git/go-git/v5/plumbing"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) MergeApprovals(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	path := r.URL.Query().Get("path")
	if path == "" {
		httpx.WriteError(w, http.StatusBadRequest, "path query parameter required")
		return
	}
	group, err := h.Store.ResolveOrgByPath(ctx, path)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not load group")
		return
	}
	if group == nil {
		httpx.WriteError(w, http.StatusNotFound, "group not found")
		return
	}
	actor := auth.FromContext(ctx)
	role := h.Store.EffectiveOrgRole(ctx, group.ID, actor.ID)
	editable := actor.IsAdmin || role == store.OrgRoleOwner || role == store.OrgRoleAdmin
	if !editable && (role == "" || r.Method == http.MethodPut) {
		httpx.WriteError(w, http.StatusForbidden, "group permission required")
		return
	}
	if r.Method == http.MethodPut {
		if !h.saveMergeApproval(w, r, group, actor) {
			return
		}
	}
	rules, err := h.Store.GroupApprovalRules(ctx, group.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not load group approval rules")
		return
	}
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"group_id": group.ID, "editable": editable, "rules": rules})
}

func (h *Handler) saveMergeApproval(w http.ResponseWriter, r *http.Request, group *store.Org, actor *store.User) bool {
	ctx := r.Context()
	var req struct {
		Branch            string `json:"branch"`
		RequiredApprovals *int   `json:"required_approvals"`
	}
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4096)).Decode(&req); err != nil || req.RequiredApprovals == nil {
		httpx.WriteError(w, http.StatusBadRequest, "provide required_approvals for a branch or the default branch")
		return false
	}
	if n := *req.RequiredApprovals; n < 0 || n > store.MaxGroupApprovals {
		httpx.WriteError(w, http.StatusBadRequest, "required_approvals must be between 0 and 100")
		return false
	}
	if req.Branch != "" && plumbing.NewBranchReferenceName(req.Branch).Validate() != nil {
		httpx.WriteError(w, http.StatusBadRequest, "provide a valid target branch name")
		return false
	}
	lock := h.lockGroupApprovalEdit(w, r, group.ID)
	if lock == nil {
		return false
	}
	defer lock.Close()
	role := h.Store.EffectiveOrgRole(ctx, group.ID, actor.ID)
	if !actor.IsAdmin && role != store.OrgRoleOwner && role != store.OrgRoleAdmin {
		httpx.WriteError(w, http.StatusForbidden, "group permission required")
		return false
	}
	if err := h.Store.SetGroupApprovalRule(ctx, group.ID, req.Branch, *req.RequiredApprovals); err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not update group approval rule")
		return false
	}
	h.Audit(r, "org.merge_approvals.configure", "org", group.ID, group.Name,
		map[string]any{"branch": req.Branch, "required_approvals": *req.RequiredApprovals})
	return true
}

func (h *Handler) lockGroupApprovalEdit(w http.ResponseWriter, r *http.Request, groupID int64) *os.File {
	root, err := h.Store.GroupApprovalRoot(r.Context(), groupID)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not load group approval scope")
		return nil
	}
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	lock, err := h.Git.LockGroupApprovals(ctx, root, true)
	if errors.Is(err, context.DeadlineExceeded) {
		w.Header().Set("Retry-After", "1")
		httpx.WriteError(w, http.StatusConflict, "repository publication is holding the group approval policy; retry shortly")
		return nil
	}
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not lock group approval policy")
		return nil
	}
	return lock
}
