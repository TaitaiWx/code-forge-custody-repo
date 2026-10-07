package http

import (
	"encoding/json"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
)

// Subgroup HTTP surface (migration 0027). Routing model: hierarchical paths
// contain slashes, which chi's URL syntax doesn't handle in the middle of a
// route. So we pass `parent_path` / `path` as a body field or query param —
// uglier than `/api/groups/novel-isr/front/subgroups` would have been, but
// keeps the routing layer simple and the API typed.
//
//   POST /api/groups/subgroups        body: {parent_path, name, description}
//   GET  /api/groups/subgroups?parent_path=novel-isr/front
//   GET  /api/groups/by-path?path=novel-isr/front
//
// Repos still live under their immediate parent in URL terms — full URL
// routing for `/{org}/{sub}/.../{repo}` is intentionally deferred.

type createSubgroupReq struct {
	ParentPath  string `json:"parent_path"`
	Name        string `json:"name"`
	Description string `json:"description"`
}

func (h *Handler) handleCreateSubgroup(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		writeError(w, http.StatusUnauthorized, "auth required")
		return
	}
	var req createSubgroupReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.ParentPath = strings.Trim(req.ParentPath, "/")
	if req.ParentPath == "" {
		writeError(w, http.StatusBadRequest, "parent_path required")
		return
	}
	if req.Name == "" {
		writeError(w, http.StatusBadRequest, "name required")
		return
	}

	parent, err := h.store.ResolveOrgByPath(r.Context(), req.ParentPath)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if parent == nil {
		writeError(w, http.StatusNotFound, "parent group not found")
		return
	}

	role := h.store.EffectiveOrgRole(r.Context(), parent.ID, u.ID)
	if !u.IsAdmin && role != store.OrgRoleOwner && role != store.OrgRoleAdmin {
		writeError(w, http.StatusForbidden, "owner/admin role required on parent")
		return
	}

	sub, err := h.store.CreateSubgroup(r.Context(), parent.ID, req.Name, req.Description, u.ID)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, sub)
}

func (h *Handler) handleListSubgroups(w http.ResponseWriter, r *http.Request) {
	parentPath := strings.Trim(r.URL.Query().Get("parent_path"), "/")
	if parentPath == "" {
		writeError(w, http.StatusBadRequest, "parent_path query param required")
		return
	}
	parent, err := h.store.ResolveOrgByPath(r.Context(), parentPath)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if parent == nil {
		writeError(w, http.StatusNotFound, "parent group not found")
		return
	}
	subs, err := h.store.ListSubgroups(r.Context(), parent.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, subs)
}

func (h *Handler) handleResolveGroupByPath(w http.ResponseWriter, r *http.Request) {
	path := strings.Trim(r.URL.Query().Get("path"), "/")
	if path == "" {
		writeError(w, http.StatusBadRequest, "path query param required")
		return
	}
	org, err := h.store.ResolveOrgByPath(r.Context(), path)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if org == nil {
		writeError(w, http.StatusNotFound, "group not found")
		return
	}
	writeJSON(w, http.StatusOK, org)
}
