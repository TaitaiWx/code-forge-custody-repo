package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

type repoDTO struct {
	ID            int64  `json:"id"`
	Owner         string `json:"owner"`
	Name          string `json:"name"`
	Description   string `json:"description"`
	IsPrivate     bool   `json:"is_private"`
	IsArchived    bool   `json:"is_archived"`
	WikiEnabled   bool   `json:"wiki_enabled"`
	ParentID      *int64 `json:"parent_id"`
	DefaultBranch string `json:"default_branch"`
	UpdatedAt     string `json:"updated_at"`
}

func toRepoDTO(r *store.Repo) repoDTO {
	return repoDTO{
		ID:            r.ID,
		Owner:         r.OwnerUsername,
		Name:          r.Name,
		Description:   r.Description,
		IsPrivate:     r.IsPrivate,
		IsArchived:    r.IsArchived,
		WikiEnabled:   r.WikiEnabled,
		ParentID:      r.ParentID,
		DefaultBranch: r.DefaultBranch,
		UpdatedAt:     r.UpdatedAt.Format("2006-01-02T15:04:05Z"),
	}
}

func (h *Handler) handleListRepos(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	repos, err := h.store.ListAccessibleRepos(r.Context(), u.ID, u.IsAdmin)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]repoDTO, 0, len(repos))
	for _, rp := range repos {
		out = append(out, toRepoDTO(rp))
	}
	writeJSON(w, http.StatusOK, out)
}

type createRepoReq struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	// IsPrivate is a *bool so we can tell "user picked public" (false) apart
	// from "user didn't say" (nil) and fall back to site_settings.default_repo_private.
	IsPrivate *bool  `json:"is_private"`
	Owner     string `json:"owner"` // optional: org name. defaults to current user.
}

func (h *Handler) handleCreateRepo(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req createRepoReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Name = strings.TrimSpace(req.Name)
	if req.Name == "" {
		writeError(w, http.StatusBadRequest, "name required")
		return
	}
	if !validRepoName(req.Name) {
		writeError(w, http.StatusBadRequest, "invalid repo name")
		return
	}

	// Determine namespace.
	namespace := u.Username
	var orgID *int64
	if req.Owner != "" && req.Owner != u.Username {
		_, oid, kind := h.store.NamespaceLookup(r.Context(), req.Owner)
		if kind != "org" {
			writeError(w, http.StatusBadRequest, "owner must be an org you belong to (or your own username)")
			return
		}
		role := h.store.OrgRoleOf(r.Context(), oid, u.ID)
		if role != store.OrgRoleOwner && role != store.OrgRoleAdmin && role != store.OrgRoleMember {
			writeError(w, http.StatusForbidden, "you are not a member of "+req.Owner)
			return
		}
		namespace = req.Owner
		orgID = &oid
	}

	// Resolve visibility: caller's value wins; otherwise fall back to site
	// setting (default_repo_private), with a final default of true (private).
	private := true
	if req.IsPrivate != nil {
		private = *req.IsPrivate
	} else if ss, err := h.store.GetSiteSettings(r.Context()); err == nil {
		private = ss.DefaultRepoPrivate
	}

	var (
		id  int64
		err error
	)
	if orgID != nil {
		id, err = h.store.CreateRepoInOrg(r.Context(), u.ID, *orgID, req.Name, req.Description, private)
	} else {
		id, err = h.store.CreateRepo(r.Context(), u.ID, req.Name, req.Description, private)
	}
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err := h.git.Init(namespace, req.Name, "main"); err != nil {
		writeError(w, http.StatusInternalServerError, "init repo: "+err.Error())
		return
	}
	h.store.RecordActivity(r.Context(), id, u.ID, "repo.created", map[string]any{
		"name": req.Name, "owner": namespace,
	})
	h.audit(r, "repo.create", "repo", id, namespace+"/"+req.Name, map[string]any{
		"private": private,
	})
	_ = h.store.IndexEntity(r.Context(), "repo", id, namespace+"/"+req.Name, req.Description)
	repo, _ := h.store.GetRepo(r.Context(), namespace, req.Name)
	if repo == nil {
		writeJSON(w, http.StatusCreated, map[string]any{"id": id})
		return
	}
	writeJSON(w, http.StatusCreated, toRepoDTO(repo))
}

func (h *Handler) handleGetRepo(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	writeJSON(w, http.StatusOK, toRepoDTO(repo))
}

func (h *Handler) handleListBranches(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	bs, err := h.git.Branches(repo.OwnerUsername, repo.Name)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if bs == nil {
		bs = []gitsvc.Branch{}
	}
	writeJSON(w, http.StatusOK, bs)
}

func (h *Handler) handleListCommits(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	ref := r.URL.Query().Get("ref")
	if ref == "" {
		ref = repo.DefaultBranch
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	if limit <= 0 || limit > 200 {
		limit = 30
	}
	cs, err := h.git.Commits(repo.OwnerUsername, repo.Name, ref, limit)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			writeJSON(w, http.StatusOK, []any{})
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, cs)
}

func (h *Handler) handleTree(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	ref := chi.URLParam(r, "ref")
	subpath := chi.URLParam(r, "*")
	entries, err := h.git.Tree(repo.OwnerUsername, repo.Name, ref, subpath)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, entries)
}

func (h *Handler) handleBlob(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	ref := chi.URLParam(r, "ref")
	path := chi.URLParam(r, "*")
	data, err := h.git.Blob(repo.OwnerUsername, repo.Name, ref, path)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			writeError(w, http.StatusNotFound, "not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.Header().Set("Content-Type", "application/octet-stream")
	_, _ = w.Write(data)
}

// loadRepo extracts {owner}/{name} from URL params, fetches the repo, and checks read perm.
func (h *Handler) loadRepo(w http.ResponseWriter, r *http.Request, requireWrite bool) (*store.Repo, bool) {
	owner := chi.URLParam(r, "owner")
	name := chi.URLParam(r, "name")
	repo, err := h.store.GetRepo(r.Context(), owner, name)
	if err != nil {
		writeError(w, http.StatusNotFound, "repo not found")
		return nil, false
	}
	// Round 24: hide soft-deleted repos behind a 404. Admins can still find
	// them via /admin/trash and restore.
	if h.store.IsRepoDeleted(r.Context(), repo.ID) {
		writeError(w, http.StatusNotFound, "repo not found")
		return nil, false
	}
	u := auth.FromContext(r.Context())
	if u == nil {
		if !repo.IsPrivate && !requireWrite {
			return repo, true
		}
		writeError(w, http.StatusUnauthorized, "unauthorized")
		return nil, false
	}
	if requireWrite {
		if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
			writeError(w, http.StatusForbidden, "forbidden")
			return nil, false
		}
	} else {
		if !h.store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
			writeError(w, http.StatusForbidden, "forbidden")
			return nil, false
		}
	}
	return repo, true
}

func validRepoName(name string) bool {
	if len(name) == 0 || len(name) > 64 {
		return false
	}
	for _, c := range name {
		switch {
		case c >= 'a' && c <= 'z':
		case c >= 'A' && c <= 'Z':
		case c >= '0' && c <= '9':
		case c == '-' || c == '_' || c == '.':
		default:
			return false
		}
	}
	return true
}
