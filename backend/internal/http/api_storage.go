package http

import (
	"encoding/json"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// =============================================================================
// Admin: trash list + restore + immediate purge
// =============================================================================

func (h *Handler) handleListTrash(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	retain := h.TrashRetain
	if retain <= 0 {
		retain = 30
	}
	items, err := h.Store.ListTrash(r.Context(), retain)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if items == nil {
		items = []store.TrashItem{}
	}
	httpx.WriteJSON(w, http.StatusOK, items)
}

func (h *Handler) handleRestoreTrash(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	kind := chi.URLParam(r, "kind")
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	switch kind {
	case "repo":
		err = h.Store.RestoreRepo(r.Context(), id)
	case "user":
		err = h.Store.RestoreUser(r.Context(), id)
	case "package":
		err = h.Store.RestorePackage(r.Context(), id)
	default:
		httpx.WriteError(w, http.StatusBadRequest, "unknown kind")
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Audit(r, "trash.restore", kind, id, "", nil)
	w.WriteHeader(http.StatusNoContent)
}

// =============================================================================
// Admin: storage dashboard (jobs, mirror, unhealthy repos, quotas)
// =============================================================================

func (h *Handler) handleStorageOverview(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	jobs, _ := h.Store.ListStorageJobs(r.Context(), 50)
	mirrors, _ := h.Store.ListMirrorRuns(r.Context(), 20)
	unhealthy, _ := h.Store.ListUnhealthyRepos(r.Context())
	// Last-known status for each well-known job kind.
	kinds := []string{"scrub", "orphan_gc", "log_prune", "artifact_prune", "trash_purge", "repo_size", "fsck", "backup_mirror"}
	last := map[string]any{}
	for _, k := range kinds {
		j, err := h.Store.LastStorageJob(r.Context(), k)
		if err == nil {
			last[k] = j
		} else {
			last[k] = nil
		}
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"recent_jobs":     jobs,
		"backup_mirrors":  mirrors,
		"unhealthy_repos": unhealthy,
		"last_run":        last,
	})
}

// Quota management — admin sets per-user; user sees own.

type setQuotaReq struct {
	QuotaBytes int64 `json:"quota_bytes"`
}

func (h *Handler) handleSetUserQuota(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	var req setQuotaReq
	if err := decodeJSON(r, &req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	if err := h.Store.SetUserQuota(r.Context(), id, req.QuotaBytes); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "quota.user.set", "user", id, "", map[string]any{"quota_bytes": req.QuotaBytes})
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleGetMyQuota(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	if u == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "unauthorized")
		return
	}
	used, limit, err := h.Store.UserQuotaUsage(r.Context(), u.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"used_bytes":  used,
		"limit_bytes": limit,
		"unlimited":   limit == 0,
	})
}

// Clear the needs_attention flag after admin verifies the repo is fine.
func (h *Handler) handleClearRepoHealth(w http.ResponseWriter, r *http.Request) {
	if !h.RequireAdmin(w, r) {
		return
	}
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "bad id")
		return
	}
	if err := h.Store.ClearRepoHealthFlag(r.Context(), id); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "repo.health.clear", "repo", id, "", nil)
	w.WriteHeader(http.StatusNoContent)
}

func decodeJSON(r *http.Request, dst any) error {
	return json.NewDecoder(r.Body).Decode(dst)
}
