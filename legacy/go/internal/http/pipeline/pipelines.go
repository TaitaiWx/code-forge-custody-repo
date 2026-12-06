package pipeline

import (
	"encoding/json"
	"fmt"
	"net/http"
	"strconv"
	"time"

	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

type pipelineDTO struct {
	ID         int64   `json:"id"`
	CommitSHA  string  `json:"commit_sha"`
	Ref        string  `json:"ref"`
	Workflow   string  `json:"workflow"`
	Status     string  `json:"status"`
	Trigger    string  `json:"trigger"`
	CreatedAt  string  `json:"created_at"`
	StartedAt  *string `json:"started_at,omitempty"`
	FinishedAt *string `json:"finished_at,omitempty"`
}

type jobDTO struct {
	ID         int64   `json:"id"`
	Name       string  `json:"name"`
	Image      string  `json:"image"`
	Status     string  `json:"status"`
	ExitCode   int     `json:"exit_code"`
	Needs      string  `json:"needs"`
	MatrixKey  string  `json:"matrix_key"`
	StartedAt  *string `json:"started_at,omitempty"`
	FinishedAt *string `json:"finished_at,omitempty"`
}

func toPipelineDTO(p *store.Pipeline) pipelineDTO {
	d := pipelineDTO{
		ID: p.ID, CommitSHA: p.CommitSHA, Ref: p.Ref, Workflow: p.Workflow,
		Status: p.Status, Trigger: p.Trigger,
		CreatedAt: p.CreatedAt.Format("2006-01-02T15:04:05Z"),
	}
	if p.StartedAt != nil {
		s := p.StartedAt.Format("2006-01-02T15:04:05Z")
		d.StartedAt = &s
	}
	if p.FinishedAt != nil {
		s := p.FinishedAt.Format("2006-01-02T15:04:05Z")
		d.FinishedAt = &s
	}
	return d
}

func toJobDTO(j *store.Job) jobDTO {
	d := jobDTO{
		ID: j.ID, Name: j.Name, Image: j.Image, Status: j.Status, ExitCode: j.ExitCode,
		Needs: j.Needs, MatrixKey: j.MatrixKey,
	}
	if j.StartedAt != nil {
		s := j.StartedAt.Format("2006-01-02T15:04:05Z")
		d.StartedAt = &s
	}
	if j.FinishedAt != nil {
		s := j.FinishedAt.Format("2006-01-02T15:04:05Z")
		d.FinishedAt = &s
	}
	return d
}

func (h *Handler) ListPipelines(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	limit, _ := strconv.Atoi(r.URL.Query().Get("limit"))
	ps, err := h.Store.ListPipelines(r.Context(), repo.ID, limit)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]pipelineDTO, 0, len(ps))
	for _, p := range ps {
		out = append(out, toPipelineDTO(p))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

func (h *Handler) GetPipeline(w http.ResponseWriter, r *http.Request) {
	p, ok := h.LoadPipeline(w, r, "id", false)
	if !ok {
		return
	}
	jobs, err := h.Store.ListJobs(r.Context(), p.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not load pipeline jobs")
		return
	}
	jdtos := make([]jobDTO, 0, len(jobs))
	for _, j := range jobs {
		jdtos = append(jdtos, toJobDTO(j))
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"pipeline": toPipelineDTO(p),
		"jobs":     jdtos,
	})
}

func (h *Handler) JobLogs(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	job, ok := h.LoadJob(w, r, repo.ID)
	if !ok {
		return
	}
	from, _ := strconv.ParseInt(r.URL.Query().Get("from"), 10, 64)
	logs, err := h.Store.ListJobLogs(r.Context(), job.ID, from)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(logs))
	for _, l := range logs {
		out = append(out, map[string]any{
			"seq":       l.Seq,
			"timestamp": l.Timestamp.Format("2006-01-02T15:04:05.000Z"),
			"stream":    l.Stream,
			"line":      l.Line,
		})
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// SSE endpoint: streams new log events as they happen, then closes when the job finishes.
// Replays existing logs first (so a fresh subscriber sees the whole history).
func (h *Handler) JobLogsStream(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	job, ok := h.LoadJob(w, r, repo.ID)
	if !ok {
		return
	}
	jid := job.ID
	flusher, ok := w.(http.Flusher)
	if !ok {
		httpx.WriteError(w, http.StatusInternalServerError, "streaming unsupported")
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("X-Accel-Buffering", "no")

	ctx := r.Context()
	var next int64
	if n, err := strconv.ParseInt(r.Header.Get("Last-Event-ID"), 10, 64); err == nil && n >= 0 && n < 1<<63-1 {
		next = n + 1
	}
	var wake <-chan ci.LogEvent
	if h.CI != nil {
		var cancel func()
		wake, cancel = h.CI.Subscribe(jid)
		defer cancel()
	}
	poll := time.NewTicker(time.Second)
	defer poll.Stop()
	keepAlive := time.NewTicker(15 * time.Second)
	defer keepAlive.Stop()
	finish := false
	for ctx.Err() == nil {
		const batchSize = 256
		logs, err := h.Store.ListJobLogBatch(ctx, jid, next, batchSize)
		if err != nil {
			return
		}
		for _, l := range logs {
			payload := map[string]any{
				"seq": l.Seq, "stream": l.Stream, "line": l.Line,
				"timestamp": l.Timestamp.Format("2006-01-02T15:04:05.000Z"),
			}
			data, _ := json.Marshal(payload)
			if _, err := fmt.Fprintf(w, "id: %d\ndata: %s\n\n", l.Seq, data); err != nil {
				return
			}
			next = l.Seq + 1
		}
		flusher.Flush()
		if len(logs) == batchSize {
			continue
		}
		if finish || h.CI == nil {
			_, _ = fmt.Fprint(w, "event: end\ndata: {}\n\n")
			flusher.Flush()
			return
		}
		current, err := h.Store.GetJob(ctx, jid)
		if err != nil {
			return
		}
		// Run one final read after the terminal update to drain the tail.
		switch current.Status {
		case "success", "failure", "canceled":
			finish = true
		}
		select {
		case <-ctx.Done():
			return
		case _, ok := <-wake:
			if !ok {
				wake = nil
			}
		case <-poll.C:
		case <-keepAlive.C:
			fmt.Fprintf(w, ": ping\n\n")
			flusher.Flush()
		}
	}
}

// --- CI controls (cancel + retry + artifacts) ---

func (h *Handler) CancelPipeline(w http.ResponseWriter, r *http.Request) {
	pipeline, ok := h.loadPipelineForAction(w, r)
	if !ok {
		return
	}
	if h.CI == nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "CI not configured")
		return
	}
	if err := h.CI.Cancel(pipeline.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not cancel pipeline")
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) RetryPipeline(w http.ResponseWriter, r *http.Request) {
	pipeline, ok := h.loadPipelineForAction(w, r)
	if !ok {
		return
	}
	if pipeline.Trigger == ci.MergeQueueTrigger {
		httpx.WriteError(w, http.StatusConflict, "requeue the pull request to run merge queue checks again")
		return
	}
	if h.CI == nil {
		httpx.WriteError(w, http.StatusServiceUnavailable, "CI not configured")
		return
	}
	newID, err := h.CI.Retry(r.Context(), pipeline.ID)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"new_pipeline_id": newID})
}

func (h *Handler) loadPipelineForAction(w http.ResponseWriter, r *http.Request) (*store.Pipeline, bool) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return nil, false
	}
	pipeline, ok := h.LoadRepoPipeline(w, r, repo.ID, "id")
	if !ok || !h.CheckPipelineTagAccess(w, r, repo, pipeline) {
		return nil, false
	}
	return pipeline, true
}
