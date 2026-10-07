package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"path/filepath"
	"strconv"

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
}

func toOrgDTO(o *store.Org) orgDTO {
	return orgDTO{
		ID: o.ID, Name: o.Name, Description: o.Description,
		CreatedAt: o.CreatedAt.Format("2006-01-02T15:04:05Z"),
	}
}

type createOrgReq struct {
	Name        string `json:"name"`
	Description string `json:"description"`
}

func (h *Handler) handleCreateOrg(w http.ResponseWriter, r *http.Request) {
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
	_ = h.Store.IndexEntity(r.Context(), "user", -o.ID, o.Name, o.Description) // index orgs in entity FTS too (negate id to avoid collision)
	h.Store.RecordActivity(r.Context(), 0, u.ID, "org.created", map[string]any{"name": o.Name})
	httpx.WriteJSON(w, http.StatusCreated, toOrgDTO(o))
}

func (h *Handler) handleGetOrg(w http.ResponseWriter, r *http.Request) {
	name := chi.URLParam(r, "name")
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

func (h *Handler) handleUpdateOrg(w http.ResponseWriter, r *http.Request) {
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

func (h *Handler) handleAddOrgMember(w http.ResponseWriter, r *http.Request) {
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
	if err := h.Store.AddOrgMember(r.Context(), o.ID, target.ID, req.Role); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleRemoveOrgMember(w http.ResponseWriter, r *http.Request) {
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
	if err := h.Store.RemoveOrgMember(r.Context(), o.ID, target.ID); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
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

func (h *Handler) handleMyOrgs(w http.ResponseWriter, r *http.Request) {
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

// --- Repo transfer (move to a new namespace) ---

type transferReq struct {
	NewOwner string `json:"new_owner"` // username OR org name
}

func (h *Handler) handleTransferRepo(w http.ResponseWriter, r *http.Request) {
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

// --- Saved replies ---

type savedReplyDTO struct {
	ID    int64  `json:"id"`
	Title string `json:"title"`
	Body  string `json:"body"`
}

func (h *Handler) handleListSavedReplies(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	rs, err := h.Store.ListSavedReplies(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]savedReplyDTO, 0, len(rs))
	for _, sr := range rs {
		out = append(out, savedReplyDTO{ID: sr.ID, Title: sr.Title, Body: sr.Body})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type createSavedReplyReq struct {
	Title string `json:"title"`
	Body  string `json:"body"`
}

func (h *Handler) handleCreateSavedReply(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req createSavedReplyReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	id, err := h.Store.CreateSavedReply(r.Context(), u.ID, req.Title, req.Body)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
}

func (h *Handler) handleDeleteSavedReply(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	if err := h.Store.DeleteSavedReply(r.Context(), u.ID, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
