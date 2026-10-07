package http

import (
	"context"
	"errors"
	"net/http"
	"strconv"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// POST /api/repos/{owner}/{name}/pipelines/{pid}/jobs/{jid}/trigger
//
// Trigger a manual-gated job (workflow YAML had `when: manual`). The job
// transitions from 'manual_pending' back to 'pending', the engine re-enqueues
// the pipeline, and the next scheduler pass launches it like any other job.
//
// Permission: repo write. Manual jobs are typically used for "deploy to prod"
// where you DON'T want every CI viewer to be able to fire them.
func (h *Handler) handleTriggerManualJob(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required to trigger a manual job")
		return
	}

	pid, err := strconv.ParseInt(chi.URLParam(r, "pipeline_id"), 10, 64)
	if err != nil || pid <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid pipeline_id")
		return
	}
	jid, err := strconv.ParseInt(chi.URLParam(r, "job_id"), 10, 64)
	if err != nil || jid <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid job_id")
		return
	}

	if err := h.Store.TriggerManualJob(r.Context(), jid); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusConflict, "job is not in manual_pending state (already triggered, running, or finished)")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}

	// Re-enqueue the parent pipeline so the scheduler picks up the job.
	if h.CI != nil {
		h.CI.Enqueue(pid)
	}

	go h.Events.Emit(context.Background(), repo.ID, "ci.manual_triggered", map[string]any{
		"pipeline_id":  pid,
		"job_id":       jid,
		"triggered_by": u.Username,
		"repo":         map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})

	w.WriteHeader(http.StatusNoContent)
}
