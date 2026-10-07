package pipeline

import (
	"encoding/json"
	"fmt"
	"net/http"
	"strconv"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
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
	_, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	pid, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	p, err := h.Store.GetPipeline(r.Context(), pid)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "pipeline not found")
		return
	}
	jobs, _ := h.Store.ListJobs(r.Context(), pid)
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
	_, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	jid, err := strconv.ParseInt(chi.URLParam(r, "job_id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid job_id")
		return
	}
	from, _ := strconv.ParseInt(r.URL.Query().Get("from"), 10, 64)
	logs, err := h.Store.ListJobLogs(r.Context(), jid, from)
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
	_, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	jid, err := strconv.ParseInt(chi.URLParam(r, "job_id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid job_id")
		return
	}
	flusher, ok := w.(http.Flusher)
	if !ok {
		httpx.WriteError(w, http.StatusInternalServerError, "streaming unsupported")
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("X-Accel-Buffering", "no")

	// Replay existing logs.
	if logs, err := h.Store.ListJobLogs(r.Context(), jid, 0); err == nil {
		for _, l := range logs {
			payload := map[string]any{
				"seq": l.Seq, "stream": l.Stream, "line": l.Line,
				"timestamp": l.Timestamp.Format("2006-01-02T15:04:05.000Z"),
			}
			data, _ := json.Marshal(payload)
			fmt.Fprintf(w, "data: %s\n\n", data)
		}
		flusher.Flush()
	}

	// Subscribe to new events.
	if h.CI == nil {
		fmt.Fprintf(w, "event: end\ndata: {}\n\n")
		flusher.Flush()
		return
	}
	ch, cancel := h.CI.Subscribe(jid)
	defer cancel()

	keepAlive := time.NewTicker(15 * time.Second)
	defer keepAlive.Stop()

	for {
		select {
		case <-r.Context().Done():
			return
		case ev, ok := <-ch:
			if !ok {
				fmt.Fprintf(w, "event: end\ndata: {}\n\n")
				flusher.Flush()
				return
			}
			data, _ := json.Marshal(map[string]any{
				"seq": ev.Seq, "stream": ev.Stream, "line": ev.Line,
				"timestamp": ev.Timestamp.Format("2006-01-02T15:04:05.000Z"),
			})
			fmt.Fprintf(w, "data: %s\n\n", data)
			flusher.Flush()
		case <-keepAlive.C:
			fmt.Fprintf(w, ": ping\n\n")
			flusher.Flush()
		}
	}
}

// --- CI controls (cancel + retry + artifacts) ---

func (h *Handler) CancelPipeline(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	pid, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	h.CI.Cancel(pid)
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) RetryPipeline(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}
	pid, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	newID, err := h.CI.Retry(r.Context(), pid)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"new_pipeline_id": newID})
}
