package aiapi

import (
	"context"
	"encoding/json"
	"fmt"
	"net/http"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/ai"
	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
)

// ---------- AI Q&A streaming ----------
//
// SSE stream: each delta arrives as `data: {"chunk": "..."}` and the final
// frame is `data: {"sources":[...], "model": "...", "done": true}`.

func (h *Handler) RepoAskStream(w http.ResponseWriter, r *http.Request) {
	if h.AI == nil || !h.AI.Enabled() {
		httpx.WriteError(w, http.StatusServiceUnavailable, "AI provider not configured on this instance")
		return
	}
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	var req askReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	q := strings.TrimSpace(req.Question)
	if q == "" {
		httpx.WriteError(w, http.StatusBadRequest, "question is empty")
		return
	}
	if len(q) > 1000 {
		q = q[:1000]
	}
	ref := req.Ref
	if ref == "" {
		ref = repo.DefaultBranch
	}

	flusher, ok := w.(http.Flusher)
	if !ok {
		httpx.WriteError(w, http.StatusInternalServerError, "streaming unsupported")
		return
	}
	w.Header().Set("Content-Type", "text/event-stream")
	w.Header().Set("Cache-Control", "no-cache")
	w.Header().Set("X-Accel-Buffering", "no") // tell nginx not to buffer

	send := func(payload any) {
		b, _ := json.Marshal(payload)
		fmt.Fprintf(w, "data: %s\n\n", b)
		flusher.Flush()
	}

	hits, err := h.Store.SearchFilesInRepo(r.Context(), repo.ID, ref, extractKeywords(q), 5, 4000)
	if err != nil {
		send(map[string]any{"error": err.Error(), "done": true})
		return
	}

	var b strings.Builder
	b.WriteString("You are answering a question about a software project. ")
	b.WriteString("Use ONLY the excerpts below as evidence. ")
	b.WriteString("Cite file paths inline with backticks. ")
	b.WriteString("If the excerpts don't contain the answer, say so plainly.\n\n")
	if len(hits) == 0 {
		b.WriteString("(No matching files were found in the index for this question.)\n\n")
	} else {
		for _, h := range hits {
			fmt.Fprintf(&b, "--- %s ---\n%s\n\n", h.Path, h.Body)
		}
	}
	b.WriteString("Question: ")
	b.WriteString(q)

	ctx, cancel := context.WithTimeout(r.Context(), 90*time.Second)
	defer cancel()

	streamErr := h.AI.ChatStream(ctx, []ai.Message{
		{Role: "system", Content: "You answer software-engineering questions strictly grounded in the user-supplied code excerpts. When the answer is not in the excerpts, reply: 'I can't find that in this repo.'"},
		{Role: "user", Content: b.String()},
	}, func(delta string) {
		send(map[string]any{"chunk": delta})
	})

	sources := make([]askRespSource, 0, len(hits))
	for _, h := range hits {
		sources = append(sources, askRespSource{Path: h.Path, Snippet: h.Snippet})
	}
	final := map[string]any{"done": true, "sources": sources, "model": h.AI.Model()}
	if streamErr != nil {
		final["error"] = streamErr.Error()
	}
	send(final)

	if u := auth.FromContext(r.Context()); u != nil {
		h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "ai.ask.stream",
			map[string]any{"q_len": len(q), "hits": len(hits)})
	}
}

// ---------- Workflow YAML scaffold ----------
//
// Most users don't know what `.forge/workflow.yaml` should look like. This
// endpoint commits a sensible starter so the empty pipelines page doesn't
// dead-end. Refuses if the file already exists.

const workflowStarter = `# .forge/workflow.yaml
# Triggered on every push to any branch. See /api/docs for the full schema.

name: ci

jobs:
  test:
    runs-on: ubuntu
    image: alpine:3.20
    steps:
      - name: checkout
        run: echo "Files are auto-checked-out into the working dir."
      - name: build
        run: |
          echo "==> build"
          # Replace with your real build, e.g.:
          # go build ./...
          # npm ci && npm test
      - name: smoke
        run: echo "all good"
`

func (h *Handler) InitWorkflow(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	// Repo must already have at least one commit (we need a parent).
	empty, err := h.Git.IsEmpty(repo.OwnerUsername, repo.Name)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if empty {
		httpx.WriteError(w, http.StatusConflict, "repo is empty — initialize it first (POST /init)")
		return
	}
	branch := repo.DefaultBranch
	if !h.AllowBranchWrite(w, r, repo, branch) {
		return
	}
	// Reject if the file already exists.
	if data, err := h.Git.Blob(repo.OwnerUsername, repo.Name, branch, ".forge/workflow.yaml"); err == nil && len(data) > 0 {
		httpx.WriteError(w, http.StatusConflict, ".forge/workflow.yaml already exists")
		return
	}
	publish, _ := h.RepoPublisher(r.Context(), repo.ID, u.Username, nil)
	sha, err := h.Git.FileEdit(repo.OwnerUsername, repo.Name, branch,
		".forge/workflow.yaml", workflowStarter,
		u.Username, u.Email, "Add starter CI workflow", publish)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Store.RecordActivity(r.Context(), repo.ID, u.ID, "repo.workflow_scaffold",
		map[string]any{"branch": branch, "sha": sha})
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"sha":    sha,
		"branch": branch,
		"file":   ".forge/workflow.yaml",
	})
}
