package httpx

import (
	"errors"
	"net/http"
	"net/url"
	"path"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
)

// LoadPipeline checks repository access and resolves the pipeline in that namespace.
func (h *Server) LoadPipeline(w http.ResponseWriter, r *http.Request, param string, write bool) (*store.Pipeline, bool) {
	repo, ok := h.LoadRepo(w, r, write)
	if !ok {
		return nil, false
	}
	return h.LoadRepoPipeline(w, r, repo.ID, param)
}

// LoadRepoPipeline resolves a pipeline after repository access was checked.
func (h *Server) LoadRepoPipeline(w http.ResponseWriter, r *http.Request, repoID int64, param string) (*store.Pipeline, bool) {
	id, err := strconv.ParseInt(chi.URLParam(r, param), 10, 64)
	if err != nil || id <= 0 {
		WriteError(w, http.StatusBadRequest, "invalid pipeline id")
		return nil, false
	}
	pipeline, err := h.Store.GetRepoPipeline(r.Context(), repoID, id)
	if err != nil {
		writeResourceError(w, err, "pipeline")
		return nil, false
	}
	return pipeline, true
}

// LoadJob resolves a job in a repository whose access was already checked.
func (h *Server) LoadJob(w http.ResponseWriter, r *http.Request, repoID int64) (*store.Job, bool) {
	id, err := strconv.ParseInt(chi.URLParam(r, "job_id"), 10, 64)
	if err != nil || id <= 0 {
		WriteError(w, http.StatusBadRequest, "invalid job id")
		return nil, false
	}
	job, err := h.Store.GetRepoJob(r.Context(), repoID, id)
	if err != nil {
		writeResourceError(w, err, "job")
		return nil, false
	}
	return job, true
}

func writeResourceError(w http.ResponseWriter, err error, resource string) {
	if errors.Is(err, store.ErrNotFound) {
		WriteError(w, http.StatusNotFound, resource+" not found")
		return
	}
	WriteError(w, http.StatusInternalServerError, "could not load "+resource)
}

func (h *Server) LoadIssue(w http.ResponseWriter, r *http.Request) (*store.Issue, *store.Repo, bool) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return nil, nil, false
	}
	num, err := strconv.Atoi(chi.URLParam(r, "number"))
	if err != nil {
		WriteError(w, http.StatusBadRequest, "invalid number")
		return nil, nil, false
	}
	issue, err := h.Store.GetIssue(r.Context(), repo.ID, num)
	if err != nil {
		WriteError(w, http.StatusNotFound, "issue not found")
		return nil, nil, false
	}
	return issue, repo, true
}

func (h *Server) LoadPR(w http.ResponseWriter, r *http.Request) (*store.PullRequest, *store.Repo, bool) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return nil, nil, false
	}
	num, err := strconv.Atoi(chi.URLParam(r, "number"))
	if err != nil {
		WriteError(w, http.StatusBadRequest, "invalid number")
		return nil, nil, false
	}
	pr, err := h.Store.GetPR(r.Context(), repo.ID, num)
	if err != nil {
		WriteError(w, http.StatusNotFound, "PR not found")
		return nil, nil, false
	}
	return pr, repo, true
}

// LoadRepo extracts {owner}/{name} from URL params, fetches the repo, and checks read perm.
func (h *Server) LoadRepo(w http.ResponseWriter, r *http.Request, requireWrite bool) (*store.Repo, bool) {
	owner := RepoOwnerParam(r)
	if owner == "" {
		WriteError(w, http.StatusNotFound, "repo not found")
		return nil, false
	}
	name := chi.URLParam(r, "name")
	repo, err := h.Store.GetRepo(r.Context(), owner, name)
	if err != nil {
		WriteError(w, http.StatusNotFound, "repo not found")
		return nil, false
	}
	// Round 24: hide soft-deleted repos behind a 404. Admins can still find
	// them via /admin/trash and restore.
	if h.Store.IsRepoDeleted(r.Context(), repo.ID) {
		WriteError(w, http.StatusNotFound, "repo not found")
		return nil, false
	}
	u := auth.FromContext(r.Context())
	if u == nil {
		if !repo.IsPrivate && !requireWrite {
			return repo, true
		}
		WriteError(w, http.StatusUnauthorized, "unauthorized")
		return nil, false
	}
	if requireWrite {
		if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
			WriteError(w, http.StatusForbidden, "forbidden")
			return nil, false
		}
	} else {
		if !h.Store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
			WriteError(w, http.StatusForbidden, "forbidden")
			return nil, false
		}
	}
	return repo, true
}

// RepoOwnerParam accepts a hierarchical namespace encoded as one URL segment.
func RepoOwnerParam(r *http.Request) string {
	owner, err := url.PathUnescape(chi.URLParam(r, "owner"))
	if err != nil || path.Clean(owner) != owner || owner == "." || owner == ".." ||
		strings.HasPrefix(owner, "/") || strings.HasPrefix(owner, "../") || strings.Contains(owner, "\\") {
		return ""
	}
	return owner
}
