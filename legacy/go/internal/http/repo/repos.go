package repo

import (
	"encoding/json"
	"errors"
	"net/http"
	"os"
	"strconv"
	"strings"

	"github.com/fengwenxuan/forged/internal/auth"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

func (h *Handler) ListRepos(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	repos, err := h.Store.ListAccessibleRepos(r.Context(), u.ID, u.IsAdmin)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]httpx.RepoDTO, 0, len(repos))
	for _, rp := range repos {
		out = append(out, httpx.ToRepoDTO(rp))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

type createRepoReq struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	// IsPrivate is a *bool so we can tell "user picked public" (false) apart
	// from "user didn't say" (nil) and fall back to site_settings.default_repo_private.
	IsPrivate *bool  `json:"is_private"`
	Owner     string `json:"owner"` // optional: org name. defaults to current user.
}

func (h *Handler) CreateRepo(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req createRepoReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Name = strings.TrimSpace(req.Name)
	if req.Name == "" {
		httpx.WriteError(w, http.StatusBadRequest, "name required")
		return
	}
	if !httpx.ValidRepoName(req.Name) {
		httpx.WriteError(w, http.StatusBadRequest, "invalid repo name")
		return
	}

	// Determine namespace.
	namespace := u.Username
	var orgID *int64
	if req.Owner != "" && !strings.EqualFold(req.Owner, u.Username) {
		org, err := h.Store.GetOrgByName(r.Context(), req.Owner)
		if err != nil {
			httpx.WriteError(w, http.StatusBadRequest, "owner must be an org you belong to (or your own username)")
			return
		}
		role := h.Store.OrgRoleOf(r.Context(), org.ID, u.ID)
		if role != store.OrgRoleOwner && role != store.OrgRoleAdmin && role != store.OrgRoleMember {
			httpx.WriteError(w, http.StatusForbidden, "you are not a member of "+req.Owner)
			return
		}
		namespace = org.Name
		orgID = &org.ID
	}

	// Resolve visibility: caller's value wins; otherwise fall back to site
	// setting (default_repo_private), with a final default of true (private).
	private := true
	if req.IsPrivate != nil {
		private = *req.IsPrivate
	} else if ss, err := h.Store.GetSiteSettings(r.Context()); err == nil {
		private = ss.DefaultRepoPrivate
	}

	var (
		id  int64
		err error
	)
	if orgID != nil {
		id, err = h.Store.CreateRepoInOrg(r.Context(), u.ID, *orgID, req.Name, req.Description, private)
	} else {
		id, err = h.Store.CreateRepo(r.Context(), u.ID, req.Name, req.Description, private)
	}
	if err != nil {
		if errors.Is(err, store.ErrRepoNameTaken) {
			httpx.WriteError(w, http.StatusConflict, err.Error())
			return
		}
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err := h.Git.InitNew(namespace, req.Name, "main"); err != nil {
		_ = h.Store.DeleteRepo(r.Context(), id)
		if errors.Is(err, os.ErrExist) {
			httpx.WriteError(w, http.StatusConflict, "repository directory already exists")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, "init repo: "+err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), id, u.ID, "repo.created", map[string]any{
		"name": req.Name, "owner": namespace,
	})
	h.Audit(r, "repo.create", "repo", id, namespace+"/"+req.Name, map[string]any{
		"private": private,
	})
	repo, _ := h.Store.GetRepo(r.Context(), namespace, req.Name)
	if repo == nil {
		httpx.WriteJSON(w, http.StatusCreated, map[string]any{"id": id})
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, httpx.ToRepoDTO(repo))
}

func (h *Handler) GetRepo(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	uid, isAdmin := httpx.UIDFromAuth(r)
	w.Header().Set("Cache-Control", "private, no-store")
	httpx.WriteJSON(w, http.StatusOK, struct {
		httpx.RepoDTO
		CanWrite bool `json:"can_write"`
	}{httpx.ToRepoDTO(repo), !repo.IsArchived && h.Store.CanWrite(r.Context(), repo, uid, isAdmin)})
}

func (h *Handler) ListBranches(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	bs, err := h.Git.Branches(repo.OwnerUsername, repo.Name)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if bs == nil {
		bs = []gitsvc.Branch{}
	}
	httpx.WriteJSON(w, http.StatusOK, bs)
}

func (h *Handler) ListCommits(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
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
	cs, err := h.Git.Commits(repo.OwnerUsername, repo.Name, ref, limit)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			httpx.WriteJSON(w, http.StatusOK, []any{})
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, cs)
}

func (h *Handler) Tree(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ref := decodedRouteParam(r, "ref")
	subpath := decodedRouteParam(r, "*")
	entries, err := h.Git.Tree(repo.OwnerUsername, repo.Name, ref, subpath)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, entries)
}

func (h *Handler) Blob(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ref := decodedRouteParam(r, "ref")
	path := decodedRouteParam(r, "*")
	data, err := h.Git.Blob(repo.OwnerUsername, repo.Name, ref, path)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.Header().Set("Content-Type", "application/octet-stream")
	_, _ = w.Write(data)
}
