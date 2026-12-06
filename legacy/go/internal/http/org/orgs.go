package org

import (
	"encoding/json"
	"errors"
	"net/http"
	"net/url"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Orgs ---

type orgDTO struct {
	ID          int64  `json:"id"`
	Name        string `json:"name"`
	Description string `json:"description"`
	CreatedAt   string `json:"created_at"`
	ParentID    *int64 `json:"parent_id,omitempty"`
}

func toOrgDTO(o *store.Org) orgDTO {
	return orgDTO{
		ID: o.ID, Name: o.Name, Description: o.Description,
		CreatedAt: o.CreatedAt.Format("2006-01-02T15:04:05Z"), ParentID: o.ParentID,
	}
}

type createOrgReq struct {
	Name        string `json:"name"`
	Description string `json:"description"`
}

func (h *Handler) CreateOrg(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req createOrgReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	o, err := h.Store.CreateOrg(r.Context(), req.Name, req.Description, u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), 0, u.ID, "org.created", map[string]any{"name": o.Name})
	httpx.WriteJSON(w, http.StatusCreated, toOrgDTO(o))
}

func (h *Handler) GetOrg(w http.ResponseWriter, r *http.Request) {
	name, err := url.PathUnescape(chi.URLParam(r, "name"))
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "org not found")
		return
	}
	o, err := h.Store.GetOrgByName(r.Context(), name)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "org not found")
		return
	}
	members, _ := h.Store.ListOrgMembers(r.Context(), o.ID)
	repos, _ := h.Store.ListReposByOrg(r.Context(), o.ID)
	// Filter repos by viewer visibility.
	viewer := auth.FromContext(r.Context())
	uid := int64(0)
	isAdmin := false
	if viewer != nil {
		uid = viewer.ID
		isAdmin = viewer.IsAdmin
	}
	visibleRepos := []httpx.RepoDTO{}
	for _, rp := range repos {
		if h.Store.CanRead(r.Context(), rp, uid, isAdmin) {
			visibleRepos = append(visibleRepos, httpx.ToRepoDTO(rp))
		}
	}
	memberDTOs := []map[string]any{}
	for _, m := range members {
		memberDTOs = append(memberDTOs, map[string]any{
			"username": m.Username, "role": m.Role,
			"joined_at": m.JoinedAt.Format("2006-01-02T15:04:05Z"),
		})
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"org":     toOrgDTO(o),
		"members": memberDTOs,
		"repos":   visibleRepos,
	})
}

func (h *Handler) UpdateOrg(w http.ResponseWriter, r *http.Request) {
	name := chi.URLParam(r, "name")
	o, err := h.Store.GetOrgByName(r.Context(), name)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "not found")
		return
	}
	u := auth.FromContext(r.Context())
	role := h.Store.OrgRoleOf(r.Context(), o.ID, u.ID)
	if !u.IsAdmin && role != store.OrgRoleOwner && role != store.OrgRoleAdmin {
		httpx.WriteError(w, http.StatusForbidden, "org admin required")
		return
	}
	var req createOrgReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if err := h.Store.UpdateOrg(r.Context(), o.ID, req.Description); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out, _ := h.Store.GetOrgByID(r.Context(), o.ID)
	httpx.WriteJSON(w, http.StatusOK, toOrgDTO(out))
}

type addOrgMemberReq struct {
	Username string `json:"username"`
	Role     string `json:"role"`
}

func (h *Handler) AddOrgMember(w http.ResponseWriter, r *http.Request) {
	o, ok := h.loadOrgForAdmin(w, r)
	if !ok {
		return
	}
	var req addOrgMemberReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	target, err := h.Store.GetUserByUsername(r.Context(), req.Username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	lock := h.lockGroupApprovalEdit(w, r, o.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	if _, ok := h.loadOrgForAdmin(w, r); !ok {
		return
	}
	event, err := h.Store.SetOrgMemberWithAudit(r.Context(), target.ID, req.Role, httpx.AuditEventFromRequest(r, "", "org", o.ID, o.Name))
	if errors.Is(err, store.ErrOrgMemberPermission) {
		httpx.WriteError(w, http.StatusForbidden, err.Error())
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not save and audit organization membership")
		return
	}
	h.EmitAuditEvent(event)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) RemoveOrgMember(w http.ResponseWriter, r *http.Request) {
	o, ok := h.loadOrgForAdmin(w, r)
	if !ok {
		return
	}
	username := chi.URLParam(r, "username")
	target, err := h.Store.GetUserByUsername(r.Context(), username)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "user not found")
		return
	}
	lock := h.lockGroupApprovalEdit(w, r, o.ID)
	if lock == nil {
		return
	}
	defer lock.Close()
	if _, ok := h.loadOrgForAdmin(w, r); !ok {
		return
	}
	event, err := h.Store.RemoveOrgMemberWithAudit(r.Context(), target.ID, httpx.AuditEventFromRequest(r, "", "org", o.ID, o.Name))
	if errors.Is(err, store.ErrOrgMemberPermission) {
		httpx.WriteError(w, http.StatusForbidden, err.Error())
		return
	}
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not remove and audit organization membership")
		return
	}
	h.EmitAuditEvent(event)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) loadOrgForAdmin(w http.ResponseWriter, r *http.Request) (*store.Org, bool) {
	name := chi.URLParam(r, "name")
	o, err := h.Store.GetOrgByName(r.Context(), name)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "org not found")
		return nil, false
	}
	u := auth.FromContext(r.Context())
	if !u.IsAdmin {
		role := h.Store.OrgRoleOf(r.Context(), o.ID, u.ID)
		if role != store.OrgRoleOwner && role != store.OrgRoleAdmin {
			httpx.WriteError(w, http.StatusForbidden, "org admin or site admin required")
			return nil, false
		}
	}
	return o, true
}

func (h *Handler) MyOrgs(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	orgs, err := h.Store.ListOrgsForUser(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]orgDTO, 0, len(orgs))
	for _, o := range orgs {
		out = append(out, toOrgDTO(o))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}
