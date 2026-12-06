package repo

import (
	"errors"
	"net/http"
	"net/url"

	"github.com/go-chi/chi/v5"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// --- File history + blame + language stats ---

func decodedRouteParam(r *http.Request, key string) string {
	value := chi.URLParam(r, key)
	// Chi routes on RawPath when an escaped separator was supplied.
	if r.URL.RawPath != "" {
		value, _ = url.PathUnescape(value)
	}
	return value
}

func (h *Handler) FileHistory(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ref := decodedRouteParam(r, "ref")
	path := decodedRouteParam(r, "*")
	commits, err := h.Git.FileHistory(repo.OwnerUsername, repo.Name, ref, path, 100)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, commits)
}

func (h *Handler) Blame(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	ref := decodedRouteParam(r, "ref")
	path := decodedRouteParam(r, "*")
	lines, err := h.Git.Blame(repo.OwnerUsername, repo.Name, ref, path)
	if err != nil {
		if errors.Is(err, gitsvc.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, lines)
}

func (h *Handler) LanguageStats(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	stats, total, err := h.Git.LanguageStats(repo.OwnerUsername, repo.Name, repo.DefaultBranch)
	if err != nil {
		// Soft fail: callers (badges, charts) want an empty result, not a 5xx.
		// Previously we wrote `httpx.WriteError` THEN `httpx.WriteJSON`, producing two JSON
		// documents concatenated in the body — invalid wire format that broke
		// strict JSON parsers downstream.
		httpx.WriteJSON(w, http.StatusOK, map[string]any{"languages": map[string]int64{}, "total": 0})
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"languages": stats, "total": total})
}
