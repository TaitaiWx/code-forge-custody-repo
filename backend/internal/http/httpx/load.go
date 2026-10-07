package httpx

import (
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
)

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
	owner := chi.URLParam(r, "owner")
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
