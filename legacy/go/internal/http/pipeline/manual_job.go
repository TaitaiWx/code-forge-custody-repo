package pipeline

import (
	"context"
	"errors"
	"net/http"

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
func (h *Handler) TriggerManualJob(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	pipeline, ok := h.LoadRepoPipeline(w, r, repo.ID, "pipeline_id")
	if !ok || !h.CheckPipelineTagAccess(w, r, repo, pipeline) {
		return
	}
	job, ok := h.LoadJob(w, r, repo.ID)
	if !ok {
		return
	}
	if job.PipelineID != pipeline.ID {
		httpx.WriteError(w, http.StatusNotFound, "job not found")
		return
	}
	pid, jid := pipeline.ID, job.ID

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
