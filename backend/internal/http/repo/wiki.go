package repo

import (
	"encoding/json"
	"net/http"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- Wiki ---

type wikiPageDTO struct {
	Name      string `json:"name"`
	UpdatedAt string `json:"updated_at"`
	UpdatedBy string `json:"updated_by"`
}

func (h *Handler) ListWikiPages(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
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
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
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
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	if repo.IsArchived {
		httpx.WriteError(w, http.StatusForbidden, "repo is archived")
		return
	}
	page := chi.URLParam(r, "page")
	var req writeWikiReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	sha, err := h.Git.WriteWikiPage(repo.OwnerUsername, repo.Name, page, req.Content, u.Username, u.Email, req.Message)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "wiki.updated", map[string]any{"page": page, "sha": sha})
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"sha": sha})
}

func (h *Handler) DeleteWikiPage(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	page := chi.URLParam(r, "page")
	if err := h.Git.DeleteWikiPage(repo.OwnerUsername, repo.Name, page, u.Username, u.Email); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}
