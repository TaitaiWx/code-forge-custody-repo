package http

import (
	"context"
	"errors"
	"net/http"
	"strconv"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/go-chi/chi/v5"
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
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required to trigger a manual job")
		return
	}

	pid, err := strconv.ParseInt(chi.URLParam(r, "pipeline_id"), 10, 64)
	if err != nil || pid <= 0 {
		writeError(w, http.StatusBadRequest, "invalid pipeline_id")
		return
	}
	jid, err := strconv.ParseInt(chi.URLParam(r, "job_id"), 10, 64)
	if err != nil || jid <= 0 {
		writeError(w, http.StatusBadRequest, "invalid job_id")
		return
	}

	if err := h.store.TriggerManualJob(r.Context(), jid); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusConflict, "job is not in manual_pending state (already triggered, running, or finished)")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}

	// Re-enqueue the parent pipeline so the scheduler picks up the job.
	if h.ci != nil {
		h.ci.Enqueue(pid)
	}

	go h.events.Emit(context.Background(), repo.ID, "ci.manual_triggered", map[string]any{
		"pipeline_id":  pid,
		"job_id":       jid,
		"triggered_by": u.Username,
		"repo":         map[string]any{"id": repo.ID, "owner": repo.OwnerUsername, "name": repo.Name},
	})

	w.WriteHeader(http.StatusNoContent)
}
