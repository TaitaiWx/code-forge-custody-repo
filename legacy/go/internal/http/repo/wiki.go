package repo

import (
	"context"
	"encoding/json"
	"net/http"
	"os"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// --- Wiki ---

type wikiPageDTO struct {
	Name      string `json:"name"`
	UpdatedAt string `json:"updated_at"`
	UpdatedBy string `json:"updated_by"`
}

func (h *Handler) ListWikiPages(w http.ResponseWriter, r *http.Request) {
	access := h.lockWiki(w, r, false)
	if access == nil {
		return
	}
	defer access.close()
	repo := access.repo
	pages, err := h.Git.ListWikiPages(repo.OwnerUsername, repo.Name)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]wikiPageDTO, 0, len(pages))
	for _, p := range pages {
		out = append(out, wikiPageDTO{Name: p.Name, UpdatedAt: p.UpdatedAt, UpdatedBy: p.UpdatedBy})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) GetWikiPage(w http.ResponseWriter, r *http.Request) {
	access := h.lockWiki(w, r, false)
	if access == nil {
		return
	}
	defer access.close()
	repo := access.repo
	page := chi.URLParam(r, "page")
	content, err := h.Git.ReadWikiPage(repo.OwnerUsername, repo.Name, page)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "page not found")
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"name": page, "content": content})
}

type writeWikiReq struct {
	Content string `json:"content"`
	Message string `json:"message"`
}

func (h *Handler) WriteWikiPage(w http.ResponseWriter, r *http.Request) {
	var req writeWikiReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	access := h.lockWiki(w, r, true)
	if access == nil {
		return
	}
	defer access.close()
	repo, u := access.repo, access.actor
	page := chi.URLParam(r, "page")
	sha, err := h.Git.WriteWikiPage(repo.OwnerUsername, repo.Name, page, req.Content, u.Username, u.Email, req.Message)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "wiki.updated", map[string]any{"page": page, "sha": sha})
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"sha": sha})
}

func (h *Handler) DeleteWikiPage(w http.ResponseWriter, r *http.Request) {
	access := h.lockWiki(w, r, true)
	if access == nil {
		return
	}
	defer access.close()
	repo, u := access.repo, access.actor
	page := chi.URLParam(r, "page")
	if err := h.Git.DeleteWikiPage(repo.OwnerUsername, repo.Name, page, u.Username, u.Email); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type wikiAccess struct {
	repo     *store.Repo
	actor    *store.User
	queue    *os.File
	location *os.File
}

func (a *wikiAccess) close() {
	if a.location != nil {
		_ = a.location.Close()
	}
	if a.queue != nil {
		_ = a.queue.Close()
	}
}

func (h *Handler) lockWiki(w http.ResponseWriter, r *http.Request, write bool) *wikiAccess {
	repo, ok := h.LoadRepo(w, r, write)
	if !ok {
		return nil
	}
	user := auth.FromContext(r.Context())
	if user == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return nil
	}
	ctx, cancel := context.WithTimeout(r.Context(), 5*time.Second)
	defer cancel()
	access := &wikiAccess{}
	keep := false
	defer func() {
		if !keep {
			access.close()
		}
	}()
	var err error
	if write {
		access.queue, err = h.Git.LockMergeQueue(ctx, repo.ID)
		if err != nil {
			httpx.WriteError(w, http.StatusConflict, "repository policy is busy")
			return nil
		}
	}
	access.location, err = h.Git.LockRepositoryLocation(ctx, repo.ID, false)
	if err != nil {
		httpx.WriteError(w, http.StatusConflict, "repository location is busy")
		return nil
	}
	current, err := h.Store.GetActiveRepoByID(r.Context(), repo.ID)
	if err != nil || current.OwnerUsername != repo.OwnerUsername || current.Name != repo.Name {
		httpx.WriteError(w, http.StatusConflict, "repository changed; reload and retry")
		return nil
	}
	if !current.WikiEnabled {
		httpx.WriteError(w, http.StatusNotFound, "wiki is disabled")
		return nil
	}
	actor, err := h.Store.GetActiveUserByID(r.Context(), user.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return nil
	}
	if write && (current.IsArchived || !h.Store.CanWrite(r.Context(), current, actor.ID, actor.IsAdmin)) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return nil
	}
	if !write && !h.Store.CanRead(r.Context(), current, actor.ID, actor.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "forbidden")
		return nil
	}
	pending, err := h.Git.RepositoryTransferPending(current.ID)
	if err != nil || pending {
		httpx.WriteError(w, http.StatusServiceUnavailable, "repository transfer requires recovery")
		return nil
	}
	claimed, err := h.Store.IsWikiPathClaimed(r.Context(), current.OwnerUsername, current.Name)
	if err != nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "could not verify wiki path")
		return nil
	}
	if claimed || h.Git.ValidateWikiPath(current.OwnerUsername, current.Name, current.ID) != nil {
		httpx.WriteError(w, http.StatusConflict, "could not open repository wiki path")
		return nil
	}
	access.repo, access.actor = current, actor
	keep = true
	return access
}
