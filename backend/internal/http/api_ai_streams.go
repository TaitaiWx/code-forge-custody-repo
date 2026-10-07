package http

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strconv"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
)

// ---------- AI streaming variants ----------
//
// These wrap the existing one-shot endpoints with SSE so the UI doesn't sit
// blank while the model thinks. Same auth + perms as the non-stream versions.

// sseSend writes one Server-Sent Event frame and flushes.
func sseSend(w http.ResponseWriter, f http.Flusher, payload any) {
	b, _ := json.Marshal(payload)
	fmt.Fprintf(w, "data: %s\n\n", b)
	f.Flush()
}

func (h *Handler) handleAICommitMsgStream(w http.ResponseWriter, r *http.Request) {
	if h.ai == nil || !h.ai.Enabled() {
		writeError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	var req struct {
		Diff string `json:"diff"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	flusher, ok := w.(http.Flusher)
	if !ok {
		writeError(w, http.StatusInternalServerError, "streaming unsupported")
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("X-Accel-Buffering", "no")

	ctx, cancel := context.WithTimeout(r.Context(), 60*time.Second)
	defer cancel()
	err := h.ai.SuggestCommitMessageStream(ctx, req.Diff, func(delta string) {
		sseSend(w, flusher, map[string]any{"chunk": delta})
	})
	final := map[string]any{"done": true, "model": h.ai.Model()}
	if err != nil {
		final["error"] = err.Error()
	}
	sseSend(w, flusher, final)
}

func (h *Handler) handleAIDiagnoseStream(w http.ResponseWriter, r *http.Request) {
	if h.ai == nil || !h.ai.Enabled() {
		writeError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	pid, _ := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if pid <= 0 {
		writeError(w, http.StatusBadRequest, "bad pipeline id")
		return
	}
	pipe, err := h.store.GetPipeline(r.Context(), pid)
	if err != nil || pipe == nil || pipe.RepoID != repo.ID {
		writeError(w, http.StatusNotFound, "pipeline not found")
		return
	}
	jobs, err := h.store.ListJobs(r.Context(), pid)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	var failedJob int64
	for _, j := range jobs {
		if j.Status == "failure" {
			failedJob = j.ID
			break
		}
	}
	if failedJob == 0 && len(jobs) > 0 {
		failedJob = jobs[len(jobs)-1].ID
	}
	logLines, _ := h.store.ListJobLogs(r.Context(), failedJob, 0)
	logs := ""
	for _, l := range logLines {
		logs += l.Line + "\n"
	}
	summary := fmt.Sprintf("pipeline=%d status=%s ref=%s sha=%s", pipe.ID, pipe.Status, pipe.Ref, pipe.CommitSHA)

	flusher, ok := w.(http.Flusher)
	if !ok {
		writeError(w, http.StatusInternalServerError, "streaming unsupported")
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("X-Accel-Buffering", "no")

	ctx, cancel := context.WithTimeout(r.Context(), 90*time.Second)
	defer cancel()
	streamErr := h.ai.DiagnosePipelineStream(ctx, summary, logs, func(delta string) {
		sseSend(w, flusher, map[string]any{"chunk": delta})
	})
	final := map[string]any{"done": true, "model": h.ai.Model()}
	if streamErr != nil {
		final["error"] = streamErr.Error()
	}
	sseSend(w, flusher, final)

	if u := auth.FromContext(r.Context()); u != nil {
		h.store.RecordActivity(r.Context(), repo.ID, u.ID, "ai.diagnose.stream",
			map[string]any{"pipeline_id": pid, "logs_bytes": len(logs)})
	}
}

func (h *Handler) handleAIExplainStream(w http.ResponseWriter, r *http.Request) {
	if h.ai == nil || !h.ai.Enabled() {
		writeError(w, http.StatusServiceUnavailable, "AI not configured")
		return
	}
	var req struct {
		Language string `json:"language"`
		Code     string `json:"code"`
	}
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Code == "" {
		writeError(w, http.StatusBadRequest, "code is empty")
		return
	}
	flusher, ok := w.(http.Flusher)
	if !ok {
		writeError(w, http.StatusInternalServerError, "streaming unsupported")
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("X-Accel-Buffering", "no")

	ctx, cancel := context.WithTimeout(r.Context(), 60*time.Second)
	defer cancel()
	err := h.ai.ExplainCodeStream(ctx, req.Language, req.Code, func(delta string) {
		sseSend(w, flusher, map[string]any{"chunk": delta})
	})
	final := map[string]any{"done": true, "model": h.ai.Model()}
	if err != nil {
		final["error"] = err.Error()
	}
	sseSend(w, flusher, final)
}
