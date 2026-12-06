package pipeline

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"net/http"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/ci"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// External runner protocol.
//
// Registration issues a persistent runner credential. Claim issues a separate
// job credential bound to its current lease, used for source and callbacks.

type createRunnerReq struct {
	Name   string   `json:"name"`
	Labels []string `json:"labels"`
	// Scope: "instance" (admin only), "repo" (requires repo_id), "org" (requires org_id).
	Scope  string `json:"scope"`
	RepoID *int64 `json:"repo_id"`
	OrgID  *int64 `json:"org_id"`
}

// CreateRunner requires administration of the requested scope. It returns
// the plaintext token exactly once.
func (h *Handler) CreateRunner(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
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
		if req.RepoID != nil || req.OrgID != nil {
			httpx.WriteError(w, http.StatusBadRequest, "instance runners take neither repo_id nor org_id")
			return
		}
		if !u.IsAdmin {
			httpx.WriteError(w, http.StatusForbidden, "instance runners require admin")
			return
		}
	case "repo":
		if req.RepoID == nil || *req.RepoID <= 0 || req.OrgID != nil {
			httpx.WriteError(w, http.StatusBadRequest, "scope=repo requires only repo_id")
			return
		}
		repo, err := h.Store.GetActiveRepoByID(ctx, *req.RepoID)
		if err != nil || repo == nil {
			httpx.WriteError(w, http.StatusNotFound, "repo not found")
			return
		}
		if !h.Store.CanAdminRepoCtx(ctx, repo, u.ID, u.IsAdmin) {
			httpx.WriteError(w, http.StatusForbidden, "repository administration required")
			return
		}
		repoLock, err := h.Git.LockMergeQueue(ctx, *req.RepoID)
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "repository policy is busy")
			return
		}
		defer repoLock.Close()
		repo, err = h.Store.GetActiveRepoByID(ctx, *req.RepoID)
		if err != nil || repo == nil {
			httpx.WriteError(w, http.StatusNotFound, "repo not found")
			return
		}
		if !h.Store.CanAdminRepoCtx(ctx, repo, u.ID, u.IsAdmin) {
			httpx.WriteError(w, http.StatusForbidden, "repository administration required")
			return
		}
		scope.RepoID = req.RepoID
	case "org":
		if req.OrgID == nil || *req.OrgID <= 0 || req.RepoID != nil {
			httpx.WriteError(w, http.StatusBadRequest, "scope=org requires only org_id")
			return
		}
		if !h.canAdminOrgRunner(ctx, *req.OrgID, u) {
			httpx.WriteError(w, http.StatusForbidden, "organization administration required")
			return
		}
		if _, err := h.Store.GetOrgByID(ctx, *req.OrgID); err != nil {
			httpx.WriteError(w, http.StatusNotFound, "organization not found")
			return
		}
		scope.OrgID = req.OrgID
	default:
		httpx.WriteError(w, http.StatusBadRequest, "scope must be one of: instance, repo, org")
		return
	}

	runner, plain, err := h.Store.CreateRunner(ctx, scope, req.Name, req.Labels)
	if err != nil {
		httpx.WriteError(w, http.StatusBadRequest, err.Error())
		return
	}
	h.Audit(r, "runner.create", "runner", runner.ID, runner.Name,
		map[string]any{"repo_id": runner.RepoID, "org_id": runner.OrgID})
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"runner":     runnerDTO(runner),
		"token":      plain,
		"token_note": "shown only once; store it securely",
	})
}

func (h *Handler) canAdminOrgRunner(ctx context.Context, orgID int64, user *store.User) bool {
	if user.IsAdmin {
		return true
	}
	role := h.Store.OrgRoleOf(ctx, orgID, user.ID)
	return role == store.OrgRoleOwner || role == store.OrgRoleAdmin
}

// ListRunners returns visible runners. Organization administrators may list
// the runners registered to their organization directly.
func (h *Handler) ListRunners(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	u := auth.FromContext(ctx)
	query := r.URL.Query()
	var scope *int64
	var orgScope *int64
	if oid := query.Get("org_id"); oid != "" {
		id, err := strconv.ParseInt(oid, 10, 64)
		if err != nil || id <= 0 || query.Get("repo_id") != "" {
			httpx.WriteError(w, http.StatusBadRequest, "specify a valid org_id without repo_id")
			return
		}
		if !h.canAdminOrgRunner(ctx, id, u) {
			httpx.WriteError(w, http.StatusForbidden, "organization administration required")
			return
		}
		orgScope = &id
	} else if rid := query.Get("repo_id"); rid != "" {
		id, err := strconv.ParseInt(rid, 10, 64)
		if err != nil {
			httpx.WriteError(w, http.StatusBadRequest, "invalid repo_id")
			return
		}
		repo, _ := h.Store.GetRepoByID(ctx, id)
		if repo == nil || h.Store.IsRepoDeleted(ctx, id) || !h.Store.CanRead(ctx, repo, u.ID, u.IsAdmin) {
			httpx.WriteError(w, http.StatusForbidden, "repo not visible")
			return
		}
		scope = &id
	} else if !u.IsAdmin {
		// Non-admin without a repo_id filter sees nothing useful — refuse
		// instead of leaking all instance runners.
		httpx.WriteError(w, http.StatusForbidden, "specify repo_id or org_id, or be admin")
		return
	}

	var rs []*store.Runner
	var err error
	if orgScope != nil {
		rs, err = h.Store.ListOrgRunners(ctx, *orgScope)
	} else {
		rs, err = h.Store.ListRunners(ctx, scope)
	}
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

// DeleteRunner revokes the credential for administrators of its scope.
func (h *Handler) DeleteRunner(w http.ResponseWriter, r *http.Request) {
	ctx := r.Context()
	u := auth.FromContext(ctx)
	idStr := chi.URLParam(r, "id")
	id, err := strconv.ParseInt(idStr, 10, 64)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	target, err := h.Store.GetRunnerByID(ctx, id)
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusNotFound, "runner not found")
		return
	}
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, "could not load runner")
		return
	}
	allowed := u.IsAdmin
	if !allowed && target.RepoID != nil {
		repoLock, err := h.Git.LockMergeQueue(ctx, *target.RepoID)
		if err != nil {
			httpx.WriteError(w, http.StatusServiceUnavailable, "repository policy is busy")
			return
		}
		defer repoLock.Close()
		if repo, err := h.Store.GetRepoByID(ctx, *target.RepoID); err == nil && repo != nil {
			allowed = h.Store.CanAdminRepoCtx(ctx, repo, u.ID, u.IsAdmin)
		}
	} else if !allowed && target.OrgID != nil {
		allowed = h.canAdminOrgRunner(ctx, *target.OrgID, u)
	}
	if !allowed {
		httpx.WriteError(w, http.StatusForbidden, "permission denied")
		return
	}
	if err := h.Store.DeleteRunner(ctx, id); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			httpx.WriteError(w, http.StatusNotFound, "runner not found")
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	h.Audit(r, "runner.delete", "runner", id, target.Name,
		map[string]any{"repo_id": target.RepoID, "org_id": target.OrgID})
	w.WriteHeader(http.StatusNoContent)
}

// RunnerHeartbeat is the runner protocol's keep-alive. The runner POSTs
// with its Bearer token; we record last_seen = now and return the runner's id
// + labels so it can verify its own configuration on the server side.
//
// This endpoint is intentionally CSRF-exempt because runner clients are not
// browsers (csrf.go's bearer-token clause already handles this).
func (h *Handler) RunnerHeartbeat(w http.ResponseWriter, r *http.Request) {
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

// RunnerClaim picks the first queued-external job whose label set is a
// subset of the runner's labels, atomically claims it, and returns the
// metadata the runner needs to clone + execute it.
//
// Returns 204 when no claimable job exists — runners are expected to poll
// every few seconds (or use long-polling, future).
func (h *Handler) RunnerClaim(w http.ResponseWriter, r *http.Request) {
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

	job, err := h.Store.ClaimNextJobForRunner(r.Context(), runner.ID, r.Header.Get(ci.MergeQueueRunnerHeader) == "1")
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if job == nil {
		w.WriteHeader(http.StatusNoContent)
		return
	}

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
			"workflow":   job.Workflow,
			"trigger":    job.Trigger,
			"clone_url":  fmt.Sprintf("/%s/%s.git", job.RepoOwner, job.RepoName),
		},
		"token":          job.JobToken,
		"token_ttl_secs": int(store.RunnerJobLease / time.Second),
	})
}

// ---- runner log + status callbacks ----------------------------------------

// authenticateRunnerJob checks the runner credential and current job lease.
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

	provided := r.Header.Get("X-Job-Token")
	if provided == "" {
		httpx.WriteError(w, http.StatusUnauthorized, "job token required")
		return nil, 0, false
	}
	if _, err := h.Store.CheckRunnerLease(r.Context(), runner.ID, jobID, provided); err != nil {
		writeRunnerLeaseError(w, err)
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

func (h *Handler) RunnerJobLog(w http.ResponseWriter, r *http.Request) {
	runner, jobID, ok := h.authenticateRunnerJob(w, r)
	if !ok {
		return
	}
	var req runnerLogBatch
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 1<<20)).Decode(&req); err != nil || len(req.Lines) > 128 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	logs := make([]store.JobLog, 0, len(req.Lines))
	for _, l := range req.Lines {
		if len(l.Line) > 16<<10 {
			httpx.WriteError(w, http.StatusBadRequest, "runner log line too long")
			return
		}
		stream := l.Stream
		if stream != "stdout" && stream != "stderr" && stream != "system" {
			stream = "stdout"
		}
		logs = append(logs, store.JobLog{Stream: stream, Line: l.Line})
	}
	if err := h.Store.AppendRunnerJobLogs(r.Context(), runner.ID, jobID, r.Header.Get("X-Job-Token"), logs); err != nil {
		writeRunnerLeaseError(w, err)
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type runnerJobStatusReq struct {
	Status   string `json:"status"` // "running" | "success" | "failure" | "canceled"
	ExitCode int    `json:"exit_code"`
}

func (h *Handler) RunnerJobStatus(w http.ResponseWriter, r *http.Request) {
	runner, jobID, ok := h.authenticateRunnerJob(w, r)
	if !ok {
		return
	}
	var req runnerJobStatusReq
	if err := json.NewDecoder(http.MaxBytesReader(w, r.Body, 4096)).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	ctx := r.Context()
	token := r.Header.Get("X-Job-Token")
	var err error
	switch req.Status {
	case "running":
		err = h.Store.RenewRunnerLease(ctx, runner.ID, jobID, token)
		if err == nil {
			err = h.Store.HeartbeatRunner(ctx, runner.ID)
		}
	case "success", "failure", "canceled":
		err = h.Store.CompleteExternalJob(ctx, runner.ID, jobID, token, req.Status, req.ExitCode)
	default:
		httpx.WriteError(w, http.StatusBadRequest, "invalid job status")
		return
	}
	if err != nil {
		writeRunnerLeaseError(w, err)
		return
	}

	w.WriteHeader(http.StatusNoContent)
}

func writeRunnerLeaseError(w http.ResponseWriter, err error) {
	if errors.Is(err, store.ErrNotFound) {
		httpx.WriteError(w, http.StatusGone, "job lease is no longer valid")
		return
	}
	httpx.WriteError(w, http.StatusInternalServerError, "could not update runner lease")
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
