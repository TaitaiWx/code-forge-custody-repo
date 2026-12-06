package pipeline

import (
	"encoding/hex"
	"log/slog"
	"net/http"
	"os"
	"os/exec"
	"strings"

	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// RunnerSource streams the Git objects reachable from the commit assigned to
// this job. A job can check out its immutable revision without a user PAT.
func (h *Handler) RunnerSource(w http.ResponseWriter, r *http.Request) {
	pipeline, repo, ok := h.runnerRepository(w, r)
	if !ok {
		return
	}
	sha := pipeline.CommitSHA
	if _, err := hex.DecodeString(sha); err != nil || len(sha) != 40 {
		httpx.WriteError(w, http.StatusConflict, "job has no valid commit")
		return
	}
	cmd := exec.CommandContext(r.Context(), "git", "--git-dir", h.Git.Path(repo.OwnerUsername, repo.Name), "pack-objects", "--stdout", "--revs")
	cmd.Env = append(os.Environ(), "GIT_CONFIG_GLOBAL="+os.DevNull, "GIT_CONFIG_NOSYSTEM=1")
	cmd.Stdin = strings.NewReader(sha + "\n")
	cmd.Stdout = w
	w.Header().Set("Content-Type", "application/x-git-packed-objects")
	w.Header().Set("Cache-Control", "no-store")
	w.Header().Set("Trailer", "X-Forged-Pack-Status")
	if err := cmd.Run(); err != nil {
		w.Header().Set("X-Forged-Pack-Status", "failed")
		slog.Warn("runner source pack failed", "pipeline", pipeline.ID, "error", err)
		return
	}
	w.Header().Set("X-Forged-Pack-Status", "complete")
}

// RunnerVariables resolves secrets for the claimed job repository. Credentials
// are returned only over the runner protocol, outside workflow stdout.
func (h *Handler) RunnerVariables(w http.ResponseWriter, r *http.Request) {
	pipeline, repo, ok := h.runnerRepository(w, r)
	if !ok {
		return
	}
	secrets := map[string]string{}
	if h.CI != nil {
		values, err := h.CI.JobSecrets(r.Context(), repo, pipeline)
		if err != nil {
			httpx.WriteError(w, http.StatusInternalServerError, "could not load CI variables")
			return
		}
		if values != nil {
			secrets = values
		}
	}
	w.Header().Set("Cache-Control", "no-store")
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"secrets": secrets})
}

// RunnerWorkflow serves the immutable target-branch workflow for a
// currently claimed queue validation job.
func (h *Handler) RunnerWorkflow(w http.ResponseWriter, r *http.Request) {
	pipeline, repo, ok := h.runnerRepository(w, r)
	if !ok {
		return
	}
	if pipeline.Trigger != ci.MergeQueueTrigger || pipeline.WorkflowSHA == "" {
		httpx.WriteError(w, http.StatusNotFound, "job uses its checkout workflow")
		return
	}
	data, err := h.Git.Blob(repo.OwnerUsername, repo.Name, pipeline.WorkflowSHA, pipeline.Workflow)
	if err != nil || len(data) > 1<<20 {
		httpx.WriteError(w, http.StatusConflict, "could not load the queued workflow")
		return
	}
	w.Header().Set("Content-Type", "application/yaml")
	w.Header().Set("Cache-Control", "no-store")
	_, _ = w.Write(data)
}

func (h *Handler) runnerRepository(w http.ResponseWriter, r *http.Request) (*store.Pipeline, *store.Repo, bool) {
	_, jobID, ok := h.authenticateRunnerJob(w, r)
	if !ok {
		return nil, nil, false
	}
	ctx := r.Context()
	job, err := h.Store.GetJobByID(ctx, jobID)
	if err != nil || job.Status != "running" {
		httpx.WriteError(w, http.StatusGone, "job is no longer running")
		return nil, nil, false
	}
	pipeline, err := h.Store.GetPipeline(ctx, job.PipelineID)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "pipeline not found")
		return nil, nil, false
	}
	repo, err := h.Store.GetRepoByID(ctx, pipeline.RepoID)
	if err != nil || h.Store.IsRepoDeleted(ctx, pipeline.RepoID) {
		httpx.WriteError(w, http.StatusNotFound, "repository not found")
		return nil, nil, false
	}
	return pipeline, repo, true
}
