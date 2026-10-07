package http

import (
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// External runner protocol.
//
// A runner is a process living outside forged that wants to execute CI jobs.
// Today (Phase 1) this file ships the registration / heartbeat / listing
// surface; Phase 2 will extend with a /claim endpoint that hands queued jobs
// to runners. The protocol is stable now so runner clients can be written
// against it without further breakage.
//
// Lifecycle:
//   1. Admin POST /api/admin/runners {name, labels, scope}      → {plaintext_token, runner}
//   2. Runner POST /api/runners/heartbeat (Bearer <token>)       → {ok: true, runner_id}
//   3. Runner (later) POST /api/runners/claim                    → next job or 204
//   4. Runner POST /api/runners/jobs/{id}/log   {lines: [...]}
//   5. Runner POST /api/runners/jobs/{id}/status {status, exit_code}
//
// The Bearer-token authentication is the same shape as user PATs but with the
// "forged_runner_" prefix to make them distinguishable in audit logs.

type createRunnerReq struct {
	Name   string   `json:"name"`
	Labels []string `json:"labels"`
	// Scope: "instance" (admin only), "repo" (requires repo_id), "org" (requires org_id).
	Scope  string `json:"scope"`
	RepoID *int64 `json:"repo_id"`
	OrgID  *int64 `json:"org_id"`
}

// handleCreateRunner is admin-only when scope=instance, and repo-write-only
// when scope=repo. Returns the plaintext token exactly once.
func (h *Handler) handleCreateRunner(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var req createRunnerReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	req.Name = strings.TrimSpace(req.Name)
	if req.Name == "" {
		httpx.WriteError(w, http.StatusBadRequest, "name required")
		return
	}
	scope := store.RunnerScope{}
	switch req.Scope {
	case "", "instance":
		if !u.IsAdmin {
			httpx.WriteError(w, http.StatusForbidden, "instance runners require admin")
			return
		}
	case "repo":
		if req.RepoID == nil {
			httpx.WriteError(w, http.StatusBadRequest, "repo_id required for scope=repo")
			return
		}
		// Permission check: caller must be repo write or admin.
		repo, err := h.Store.GetRepoByID(r.Context(), *req.RepoID)
		if err != nil || repo == nil {
			httpx.WriteError(w, http.StatusNotFound, "repo not found")
			return
		}
		if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
			httpx.WriteError(w, http.StatusForbidden, "write access required")
			return
		}
		scope.RepoID = req.RepoID
	case "org":
		// Phase 2 — when ListOrgRunners + org-permission helpers land. For now
		// require admin to keep the API stable but useful.
		if !u.IsAdmin {
			httpx.WriteError(w, http.StatusForbidden, "org runners are admin-only in this build")
			return
		}
		scope.OrgID = req.OrgID
	default:
		httpx.WriteError(w, http.StatusBadRequest, "scope must be one of: instance, repo, org")
		return
	}

	runner, plain, err := h.Store.CreateRunner(r.Context(), scope, req.Name, req.Labels)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"runner":     runnerDTO(runner),
		"token":      plain,
		"token_note": "shown only once; store it securely",
	})
}

// handleListRunners returns visible runners. Admin → all; repo writer → their
// repo + instance runners.
func (h *Handler) handleListRunners(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	var scope *int64
	if rid := r.URL.Query().Get("repo_id"); rid != "" {
		id, err := strconv.ParseInt(rid, 10, 64)
		if err != nil {
			httpx.WriteError(w, http.StatusBadRequest, "invalid repo_id")
			return
		}
		repo, _ := h.Store.GetRepoByID(r.Context(), id)
		if repo == nil || (!h.Store.CanRead(r.Context(), repo, u.ID, u.IsAdmin)) {
			httpx.WriteError(w, http.StatusForbidden, "repo not visible")
			return
		}
		scope = &id
	} else if !u.IsAdmin {
		// Non-admin without a repo_id filter sees nothing useful — refuse
		// instead of leaking all instance runners.
		httpx.WriteError(w, http.StatusForbidden, "specify repo_id, or be admin")
		return
	}

	rs, err := h.Store.ListRunners(r.Context(), scope)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	out := make([]map[string]any, 0, len(rs))
	for _, r := range rs {
		out = append(out, runnerDTO(r))
	}
	httpx.WriteJSON(w, http.StatusOK, out)
}

// handleDeleteRunner: admin or scope owner only.
func (h *Handler) handleDeleteRunner(w http.ResponseWriter, r *http.Request) {
	u := auth.FromContext(r.Context())
	idStr := chi.URLParam(r, "id")
	id, err := strconv.ParseInt(idStr, 10, 64)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	// Permission: any admin OR a repo writer if scope is that repo. Cheaper
	// to load the runner first.
	rs, _ := h.Store.ListRunners(r.Context(), nil)
	var target *store.Runner
	for _, runner := range rs {
		if runner.ID == id {
			target = runner
			break
		}
	}
	if target == nil {
		httpx.WriteError(w, http.StatusNotFound, "runner not found")
		return
	}
	allowed := u.IsAdmin
	if !allowed && target.RepoID != nil {
		if repo, err := h.Store.GetRepoByID(r.Context(), *target.RepoID); err == nil && repo != nil {
			allowed = h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin)
		}
	}
	if !allowed {
		httpx.WriteError(w, http.StatusForbidden, "permission denied")
		return
	}
	if err := h.Store.DeleteRunner(r.Context(), id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "runner not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

// handleRunnerHeartbeat is the runner protocol's keep-alive. The runner POSTs
// with its Bearer token; we record last_seen = now and return the runner's id
// + labels so it can verify its own configuration on the server side.
//
// This endpoint is intentionally CSRF-exempt because runner clients are not
// browsers (csrf.go's bearer-token clause already handles this).
func (h *Handler) handleRunnerHeartbeat(w http.ResponseWriter, r *http.Request) {
	tok := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
	if !strings.HasPrefix(tok, "forged_runner_") {
		httpx.WriteError(w, http.StatusUnauthorized, "runner token required")
		return
	}
	runner, err := h.Store.FindRunnerByToken(r.Context(), tok)
	if err != nil {
		httpx.WriteError(w, http.StatusUnauthorized, "invalid runner token")
		return
	}
	if err := h.Store.HeartbeatRunner(r.Context(), runner.ID); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"ok":         true,
		"runner_id":  runner.ID,
		"runner":     runner.Name,
		"labels":     runner.Labels,
		"grace_secs": int(store.RunnerHeartbeatGrace.Seconds()),
	})
}

// handleRunnerClaim picks the first queued-external job whose label set is a
// subset of the runner's labels, atomically claims it, and returns the
// metadata the runner needs to clone + execute it.
//
// Returns 204 when no claimable job exists — runners are expected to poll
// every few seconds (or use long-polling, future).
func (h *Handler) handleRunnerClaim(w http.ResponseWriter, r *http.Request) {
	tok := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
	runner, err := h.Store.FindRunnerByToken(r.Context(), tok)
	if err != nil {
		httpx.WriteError(w, http.StatusUnauthorized, "invalid runner token")
		return
	}
	// Heartbeat on every claim — runners that successfully poll obviously
	// haven't dropped, no need to require a separate /heartbeat call.
	_ = h.Store.HeartbeatRunner(r.Context(), runner.ID)

	if runner.DisabledReason != "" {
		httpx.WriteError(w, http.StatusForbidden, "runner disabled: "+runner.DisabledReason)
		return
	}

	job, err := h.Store.ClaimNextJobForRunner(r.Context(), runner.ID, runner.Labels)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if job == nil {
		w.WriteHeader(http.StatusNoContent)
		return
	}

	// Stash the per-claim token in-memory so /log + /status calls can
	// authenticate without an additional secret store. We don't use the
	// existing engine.jobTokens map (artifact uploads) to keep concerns
	// separate — same shape, different purpose.
	h.runnerJobTokens.Store(job.JobID, job.JobToken)

	httpx.WriteJSON(w, http.StatusOK, map[string]any{
		"job": map[string]any{
			"id":          job.JobID,
			"name":        job.Name,
			"image":       job.Image,
			"matrix_key":  job.MatrixKey,
			"labels":      job.Labels,
			"pipeline_id": job.PipelineID,
			"repo_id":     job.RepoID,
			"repo": map[string]any{
				"owner": job.RepoOwner,
				"name":  job.RepoName,
			},
			"ref":        job.Ref,
			"commit_sha": job.CommitSHA,
			"clone_url":  fmt.Sprintf("/%s/%s.git", job.RepoOwner, job.RepoName),
		},
		"token":          job.JobToken,
		"token_ttl_secs": 3600,
	})
}

// ---- runner log + status callbacks ----------------------------------------

// authenticateRunnerJob checks that the request bears a valid Bearer runner
// token AND that the job_token query param matches what we issued at /claim.
// Returns the runner + jobID on success, or writes an error and returns nil.
func (h *Handler) authenticateRunnerJob(w http.ResponseWriter, r *http.Request) (*store.Runner, int64, bool) {
	tok := strings.TrimPrefix(r.Header.Get("Authorization"), "Bearer ")
	runner, err := h.Store.FindRunnerByToken(r.Context(), tok)
	if err != nil {
		httpx.WriteError(w, http.StatusUnauthorized, "invalid runner token")
		return nil, 0, false
	}

	idStr := chi.URLParam(r, "id")
	jobID, err := strconv.ParseInt(idStr, 10, 64)
	if err != nil || jobID <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid job id")
		return nil, 0, false
	}

	// Verify the runner owns this job (set at /claim time).
	ownerRID, err := h.Store.JobRunnerID(r.Context(), jobID)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "job not found")
		return nil, 0, false
	}
	if ownerRID != runner.ID {
		httpx.WriteError(w, http.StatusForbidden, "this job was not claimed by this runner")
		return nil, 0, false
	}

	// Per-job token check — even if the runner token is valid, this specific
	// callback must carry the token we issued at /claim. Defends against a
	// runner that lost its claim (e.g. network blip) and shouldn't be
	// pushing more logs.
	expected, ok := h.runnerJobTokens.Load(jobID)
	if !ok {
		httpx.WriteError(w, http.StatusGone, "job token expired; re-claim")
		return nil, 0, false
	}
	provided := r.Header.Get("X-Job-Token")
	if provided == "" {
		provided = r.URL.Query().Get("job_token")
	}
	if provided == "" || expected != provided {
		httpx.WriteError(w, http.StatusUnauthorized, "invalid job_token")
		return nil, 0, false
	}

	return runner, jobID, true
}

type runnerLogBatch struct {
	Lines []runnerLogLine `json:"lines"`
}
type runnerLogLine struct {
	Stream string `json:"stream"` // "stdout" | "stderr" | "system"
	Line   string `json:"line"`
}

func (h *Handler) handleRunnerJobLog(w http.ResponseWriter, r *http.Request) {
	_, jobID, ok := h.authenticateRunnerJob(w, r)
	if !ok {
		return
	}
	var req runnerLogBatch
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	// Persist each line. AppendJobLog assigns sequence numbers atomically per
	// job_id; we don't need to track them client-side.
	for _, l := range req.Lines {
		stream := l.Stream
		if stream != "stdout" && stream != "stderr" && stream != "system" {
			stream = "stdout"
		}
		// Atomic next-seq INSERT so concurrent log pushes from the same runner
		// (or retries after network blips) never collide on the (job_id, seq)
		// PK.
		if err := h.Store.AppendJobLogAutoSeq(r.Context(), jobID, stream, l.Line); err != nil {
			// Don't fail the batch; the runner can retry later. Break here
			// so we surface the failure with a 5xx instead of silently
			// accepting half the lines.
			httpx.WriteError(w, http.StatusInternalServerError, err.Error())
			return
		}
	}
	w.WriteHeader(http.StatusNoContent)
}

type runnerJobStatusReq struct {
	Status   string `json:"status"` // "running" | "success" | "failure" | "canceled"
	ExitCode int    `json:"exit_code"`
}

func (h *Handler) handleRunnerJobStatus(w http.ResponseWriter, r *http.Request) {
	_, jobID, ok := h.authenticateRunnerJob(w, r)
	if !ok {
		return
	}
	var req runnerJobStatusReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Status == "running" {
		// Heartbeat / no-op — the row is already at 'running' from /claim.
		w.WriteHeader(http.StatusNoContent)
		return
	}
	if err := h.Store.CompleteExternalJob(r.Context(), jobID, req.Status, req.ExitCode); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusGone, "job no longer in running state")
			return
		}
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.runnerJobTokens.Delete(jobID)

	// Re-enqueue the pipeline so the in-process scheduler picks up where it
	// left off — exactly the same hook as the approval flow.
	job, err := h.Store.GetJobByID(r.Context(), jobID)
	if err == nil && h.CI != nil {
		h.CI.Enqueue(job.PipelineID)
	}

	w.WriteHeader(http.StatusNoContent)
}

// runnerDTO masks the token_hash and computes the online status.
func runnerDTO(r *store.Runner) map[string]any {
	online := r.IsOnline(store.RunnerHeartbeatGrace)
	d := map[string]any{
		"id":         r.ID,
		"name":       r.Name,
		"labels":     r.Labels,
		"online":     online,
		"created_at": r.CreatedAt,
	}
	if r.RepoID != nil {
		d["repo_id"] = *r.RepoID
	}
	if r.OrgID != nil {
		d["org_id"] = *r.OrgID
	}
	if r.LastSeen != nil {
		d["last_seen"] = *r.LastSeen
	}
	if r.DisabledReason != "" {
		d["disabled_reason"] = r.DisabledReason
	}
	return d
}
