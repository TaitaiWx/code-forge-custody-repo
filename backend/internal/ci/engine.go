package ci

import (
	"bufio"
	"context"
	"crypto/rand"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"sync"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

type Engine struct {
	// st is the data-layer dependency. Typed as the narrow PipelineStore
	// interface (see contracts.go), not the concrete *store.Store, so the
	// engine can be unit-tested with a fake store and so the store package
	// can grow new methods without rebuilding CI. *store.Store satisfies
	// it via duck-typing — the compile-time check lives in contracts.go.
	st PipelineStore
	// git is the narrow GitService interface (4 methods). `*git.Service`
	// satisfies it in production; tests pass a fake to exercise the
	// trigger / scheduler paths without a real git working tree.
	git         GitService
	workDir     string
	artifactDir string
	workers     int
	useDocker   bool
	apiBaseURL  string
	secretKey   []byte // 32-byte AES-GCM key for decrypting CI secrets

	onJobFailure       func(ctx context.Context, pipelineID, jobID int64)
	onPipelineComplete func(ctx context.Context, pipelineID int64, status string)

	// Test-only hooks. nil in production. Setting any of these lets tests
	// drive runPipeline through its state machine without spawning real
	// subprocesses (git clone, docker exec, host sh). See contracts.go.
	//
	// preparePipelineWorkspace replaces the "clone+checkout+read workflow"
	// trio: implementations populate `work` so the rest of runPipeline can
	// proceed against the on-disk file. Default uses real git.
	preparePipelineWorkspace func(ctx context.Context, repoPath, workDir, commitSHA, workflowPath string) error
	// runStepFn replaces the per-step exec/docker invocation. Returns the
	// step's exit code. Default routes to the real `runStep`.
	runStepFn func(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string) int

	queue chan int64
	stop  chan struct{}
	wg    sync.WaitGroup

	cancels   sync.Map // pipelineID -> CancelFunc
	subs      sync.Map // jobID -> *subList
	jobTokens sync.Map // jobID -> token
}

type Deps struct {
	// Store accepts anything satisfying PipelineStore. Production passes
	// the concrete *store.Store; tests pass a fake. See contracts.go for
	// the full method set.
	Store PipelineStore
	// Git is the narrow GitService interface. Production passes
	// `*git.Service`; tests pass a fake.
	Git         GitService
	WorkDir     string
	ArtifactDir string
	Workers     int
	UseDocker   bool
	APIBaseURL  string
	SecretKey   []byte

	// OnJobFailure (optional) is invoked from a goroutine after a job's final
	// status is recorded as "failure". Use it to wire AI auto-diagnose, Slack
	// pings, or a Prometheus counter. The engine package itself has no
	// AI/notification dependencies — by passing this from main.go we keep
	// /internal/ci import-free of AI / events plumbing.
	OnJobFailure func(ctx context.Context, pipelineID, jobID int64)

	// OnPipelineComplete (optional) fires after the pipeline's overall status
	// is recorded (success / failure / canceled). The HTTP layer wires this
	// to the auto-merge scanner — see api_auto_merge.go.
	OnPipelineComplete func(ctx context.Context, pipelineID int64, status string)
}

func New(d Deps) *Engine {
	if d.Workers <= 0 {
		d.Workers = 2
	}
	if d.ArtifactDir == "" {
		d.ArtifactDir = filepath.Join(d.WorkDir, "artifacts")
	}
	_ = os.MkdirAll(d.ArtifactDir, 0o755)
	useDocker := d.UseDocker
	if useDocker {
		if _, err := exec.LookPath("docker"); err != nil {
			useDocker = false
			slog.Info("ci: docker binary not found, falling back to exec mode")
		} else {
			// Binary exists, but is the daemon actually running? If not, jobs
			// will fail every single time with cryptic "Cannot connect" errors.
			// Try `docker info` with a short timeout — if it fails, fall back.
			ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
			cmd := exec.CommandContext(ctx, "docker", "info", "--format", "{{.ServerVersion}}")
			err := cmd.Run()
			cancel()
			if err != nil {
				useDocker = false
				slog.Warn("ci: docker daemon not responding, falling back to exec mode",
					"hint", "start docker daemon, or set FORGED_CI_DOCKER=false to run jobs as host subprocess")
			}
		}
	}
	if d.APIBaseURL == "" {
		d.APIBaseURL = "http://localhost:8080"
	}
	return &Engine{
		st:                 d.Store,
		git:                d.Git,
		workDir:            d.WorkDir,
		artifactDir:        d.ArtifactDir,
		workers:            d.Workers,
		useDocker:          useDocker,
		apiBaseURL:         d.APIBaseURL,
		secretKey:          d.SecretKey,
		onJobFailure:       d.OnJobFailure,
		onPipelineComplete: d.OnPipelineComplete,
		queue:              make(chan int64, 64),
		stop:               make(chan struct{}),
	}
}

func (e *Engine) Start() {
	for i := 0; i < e.workers; i++ {
		e.wg.Add(1)
		go e.worker(i)
	}
}

func (e *Engine) Stop() {
	close(e.stop)
	e.wg.Wait()
}

func (e *Engine) Enqueue(pipelineID int64) {
	select {
	case e.queue <- pipelineID:
	default:
		slog.Warn("ci: queue full, dropping pipeline", "id", pipelineID)
	}
}

// VerifyJobToken returns the job ID a token was issued for, or 0 if unknown.
// Used by the artifact upload endpoint to authenticate the running job.
func (e *Engine) VerifyJobToken(token string) int64 {
	var found int64
	e.jobTokens.Range(func(k, v any) bool {
		if v.(string) == token {
			found = k.(int64)
			return false
		}
		return true
	})
	return found
}

func (e *Engine) ArtifactDir() string { return e.artifactDir }

// Stats returns a snapshot of the engine's runtime state for the admin
// "system → queues" panel.
type EngineStats struct {
	Workers       int  `json:"workers"`
	QueueDepth    int  `json:"queue_depth"`
	QueueCap      int  `json:"queue_cap"`
	UseDocker     bool `json:"use_docker"`
	ActiveCancels int  `json:"active_cancels"`
	IssuedTokens  int  `json:"issued_tokens"`
}

func (e *Engine) Stats() EngineStats {
	st := EngineStats{
		Workers:    e.workers,
		QueueDepth: len(e.queue),
		QueueCap:   cap(e.queue),
		UseDocker:  e.useDocker,
	}
	e.cancels.Range(func(_, _ any) bool { st.ActiveCancels++; return true })
	e.jobTokens.Range(func(_, _ any) bool { st.IssuedTokens++; return true })
	return st
}

// Cancel marks the pipeline as canceled (best-effort: in-flight steps run to
// completion of the current command, then the loop bails).
func (e *Engine) Cancel(pipelineID int64) {
	if v, ok := e.cancels.Load(pipelineID); ok {
		v.(context.CancelFunc)()
	}
}

// TriggerManual is the workflow_dispatch entry point. Same as TriggerPush
// but tags the pipeline with trigger="manual" and the dispatcher username.
func (e *Engine) TriggerManual(ctx context.Context, repo *store.Repo, ref, commitSHA, dispatcher string) (int64, error) {
	return e.triggerWith(ctx, repo, ref, commitSHA, "manual")
}

// TriggerScheduled is the cron entry point.
func (e *Engine) TriggerScheduled(ctx context.Context, repo *store.Repo, ref, commitSHA string) (int64, error) {
	return e.triggerWith(ctx, repo, ref, commitSHA, "schedule")
}

// TriggerPush is called by the push hook. Loads workflow at commit, expands
// matrix, creates Pipeline + Jobs, and enqueues.
func (e *Engine) TriggerPush(ctx context.Context, repo *store.Repo, ref, commitSHA string) (int64, error) {
	return e.triggerWith(ctx, repo, ref, commitSHA, "push")
}

func (e *Engine) triggerWith(ctx context.Context, repo *store.Repo, ref, commitSHA, trigger string) (int64, error) {
	owner := repo.OwnerUsername
	name := repo.Name
	branch := strings.TrimPrefix(ref, "refs/heads/")

	// Try the legacy single-file paths first; then enumerate .github/workflows/*.
	candidates := []string{".forge/workflow.yaml", ".forge/workflow.yml"}
	for _, fname := range e.git.ListDir(owner, name, commitSHA, ".github/workflows") {
		lf := strings.ToLower(fname)
		if strings.HasSuffix(lf, ".yml") || strings.HasSuffix(lf, ".yaml") {
			candidates = append(candidates, ".github/workflows/"+fname)
		}
	}
	var lastPipelineID int64
	for _, p := range candidates {
		data, err := e.git.Blob(owner, name, commitSHA, p)
		if err != nil {
			continue
		}
		wf, err := ParseWorkflow(data)
		if err != nil {
			slog.Warn("ci: parse workflow", "path", p, "err", err)
			continue
		}
		// Filter by trigger: if the workflow declares 'on:' and our trigger
		// isn't in it, skip. Empty/wildcard = run on all.
		if !workflowMatchesTrigger(wf, trigger) {
			continue
		}
		pipeline, err := e.st.CreatePipeline(ctx, repo.ID, commitSHA, branch, p, trigger)
		if err != nil {
			return 0, err
		}
		for jobName, job := range wf.Jobs {
			needs := strings.Join(expandNeeds(job, wf), ",")
			labels := job.Labels()
			labelsCSV := strings.Join(labels, ",")
			for _, combo := range job.ExpandMatrix() {
				image := SubstMatrix(job.Image, combo.Vars)
				if image == "" {
					image = mapRunsOn(SubstMatrix(job.RunsOnString(), combo.Vars))
				}
				fullName := jobName
				if combo.Key != "" {
					fullName = jobName + " (" + combo.Key + ")"
				}
				if _, err := e.st.CreateJobFull(ctx, pipeline.ID, fullName, image, needs, combo.Key, labelsCSV); err != nil {
					return 0, err
				}
			}
		}
		e.Enqueue(pipeline.ID)
		lastPipelineID = pipeline.ID
	}
	return lastPipelineID, nil
}

// workflowMatchesTrigger checks the workflow's `on:` against the actual trigger.
// "push", "pull_request", "workflow_dispatch", "schedule" are recognized.
func workflowMatchesTrigger(wf *Workflow, trigger string) bool {
	triggers := wf.Triggers()
	if len(triggers) == 0 {
		return true
	}
	for _, t := range triggers {
		if t == trigger || (t == "*" || t == "any") {
			return true
		}
	}
	return false
}

// Retry creates a new pipeline at the same commit and enqueues it.
func (e *Engine) Retry(ctx context.Context, pipelineID int64) (int64, error) {
	old, err := e.st.GetPipeline(ctx, pipelineID)
	if err != nil {
		return 0, err
	}
	repo, err := e.st.GetRepoByID(ctx, old.RepoID)
	if err != nil {
		return 0, err
	}
	return e.TriggerPush(ctx, repo, "refs/heads/"+old.Ref, old.CommitSHA)
}

func expandNeeds(job Job, wf *Workflow) []string {
	out := []string{}
	for _, n := range job.NeedsList() {
		if _, ok := wf.Jobs[n]; ok {
			out = append(out, n)
		}
	}
	return out
}

func (e *Engine) worker(id int) {
	defer e.wg.Done()
	for {
		select {
		case <-e.stop:
			return
		case pid := <-e.queue:
			ctx, cancel := context.WithCancel(context.Background())
			e.cancels.Store(pid, cancel)
			if err := e.runPipeline(ctx, pid); err != nil {
				slog.Warn("ci: pipeline failed", "worker", id, "pipeline", pid, "err", err)
			}
			e.cancels.Delete(pid)
			cancel()
		}
	}
}

func (e *Engine) runPipeline(ctx context.Context, pipelineID int64) error {
	pipeline, err := e.st.GetPipeline(ctx, pipelineID)
	if err != nil {
		return err
	}
	// Re-entry: a pipeline that was parked on `awaiting_approval` is allowed
	// back into the worker once the approval API re-enqueues it. Anything
	// else terminal (success/failure/canceled) is a no-op.
	if pipeline.Status != "pending" && pipeline.Status != "awaiting_approval" {
		return nil
	}
	if err := e.st.UpdatePipelineStatus(ctx, pipelineID, "running"); err != nil {
		return err
	}

	work := filepath.Join(e.workDir, fmt.Sprintf("p%d", pipelineID))
	_ = os.RemoveAll(work)
	if err := os.MkdirAll(work, 0o755); err != nil {
		return err
	}
	defer os.RemoveAll(work)

	repo, err := e.st.GetRepoByID(ctx, pipeline.RepoID)
	if err != nil {
		return err
	}
	repoPath := e.git.Path(repo.OwnerUsername, repo.Name)
	if e.preparePipelineWorkspace != nil {
		// Test hook: implementation is responsible for populating `work` so
		// the subsequent workflow read succeeds.
		if err := e.preparePipelineWorkspace(ctx, repoPath, work, pipeline.CommitSHA, pipeline.Workflow); err != nil {
			return fmt.Errorf("prepare workspace: %w", err)
		}
	} else {
		clone := exec.CommandContext(ctx, "git", "clone", "--quiet", repoPath, work)
		if out, err := clone.CombinedOutput(); err != nil {
			return fmt.Errorf("git clone: %w (%s)", err, string(out))
		}
		checkout := exec.CommandContext(ctx, "git", "-C", work, "checkout", "--quiet", pipeline.CommitSHA)
		if out, err := checkout.CombinedOutput(); err != nil {
			return fmt.Errorf("git checkout: %w (%s)", err, string(out))
		}
	}

	wfData, err := os.ReadFile(filepath.Join(work, pipeline.Workflow))
	if err != nil {
		return fmt.Errorf("read workflow: %w", err)
	}
	wf, err := ParseWorkflow(wfData)
	if err != nil {
		return err
	}

	jobs, err := e.st.ListJobs(ctx, pipelineID)
	if err != nil {
		return err
	}

	// Build dependency-aware schedule. Matrix-expanded jobs share the same base
	// name; needs are resolved against base names (so "needs: [test]" waits for
	// every matrix combo of test).
	//
	// Re-entry: if a job already finished on a prior run (the pipeline was
	// parked for approval and we're now resuming), seed its status from the DB
	// so we don't re-execute it.
	statusByBase := map[string]string{} // base name -> aggregate status (success/failure/awaiting_approval)
	pendingByBase := map[string]int{}   // base name -> remaining count (jobs that still need to run)
	jobsByBase := map[string][]*store.Job{}
	preCompleted := map[int64]string{} // jobID -> status (success/failure/canceled) for already-finished jobs
	for _, j := range jobs {
		base := baseName(j.Name)
		jobsByBase[base] = append(jobsByBase[base], j)
		statusByBase[base] = ""
		switch j.Status {
		case "success", "failure", "canceled":
			preCompleted[j.ID] = j.Status
			if statusByBase[base] == "" || j.Status == "failure" {
				statusByBase[base] = j.Status
			}
		default:
			pendingByBase[base]++
		}
	}

	// Helper: a base is ready when all its needs are completed AND succeeded.
	baseSpec := map[string]Job{}
	for n, j := range wf.Jobs {
		baseSpec[n] = j
	}

	results := make(chan struct {
		base   string
		status string
	}, len(jobs))

	type runUnit struct {
		j      *store.Job
		spec   Job
		combo  MatrixCombo
		envAll map[string]string
	}

	launch := func(u runUnit) {
		go func() {
			status := e.runJob(ctx, work, repo, pipeline, u.j, u.spec, u.combo, u.envAll)
			results <- struct {
				base   string
				status string
			}{base: baseName(u.j.Name), status: status}
		}()
	}

	// Launch jobs whose deps are satisfied. Keep looping as deps complete.
	launched := map[int64]bool{}
	for jid := range preCompleted {
		launched[jid] = true // already done in a prior run, don't relaunch
	}
	// canLaunch reports whether `j` is eligible for the next scheduling
	// pass. The condition is "all needs have finished (regardless of
	// outcome)" — NOT "all needs succeeded". Why: the inner launch loop
	// has a `depsFailed` branch that explicitly cancels jobs whose needs
	// failed (lines further down). If canLaunch also gated on success,
	// dep-failed jobs would never reach that branch — they'd stay
	// pending-forever, the scheduler would block on the results channel
	// waiting for a job that never ran, and the whole pipeline would
	// deadlock. Caught by TestRunPipeline_Needs_AFailsBCanceled.
	canLaunch := func(j *store.Job) bool {
		if launched[j.ID] {
			return false
		}
		needs := splitCSV(j.Needs)
		for _, dep := range needs {
			if pendingByBase[dep] > 0 {
				return false
			}
		}
		return true
	}

	awaitingApprovalSeen := false
	cycleGuard := 0
	totalToFinish := len(jobs) - len(preCompleted)
	for completed := 0; completed < totalToFinish; {
		// Launch any newly-ready jobs.
		progress := false
		for _, j := range jobs {
			if !canLaunch(j) {
				continue
			}
			// If any dep failed, mark this and its base as failure without running.
			depsFailed := false
			for _, dep := range splitCSV(j.Needs) {
				if statusByBase[dep] != "success" {
					depsFailed = true
					break
				}
			}
			if depsFailed {
				_ = e.st.UpdateJobStatus(ctx, j.ID, "canceled", 0)
				e.appendLog(ctx, j.ID, "system", fmt.Sprintf("==> Skipped: dep %v not satisfied", j.Needs))
				e.closeSubs(j.ID)
				launched[j.ID] = true
				results <- struct {
					base   string
					status string
				}{base: baseName(j.Name), status: "canceled"}
				progress = true
				continue
			}
			combo := comboFromKey(j.MatrixKey)
			spec := baseSpec[baseName(j.Name)]
			env := map[string]string{}
			for k, v := range wf.Env {
				env[k] = SubstMatrix(v, combo.Vars)
			}
			for k, v := range spec.Env {
				env[k] = SubstMatrix(v, combo.Vars)
			}
			launched[j.ID] = true

			// Self-hosted dispatch (B2): if the job's runs-on includes
			// "self-hosted", hand it off to the external runner pool instead
			// of executing in-process. The job goes to status='queued-external'
			// and the pipeline pauses (re-enqueued by the runner /status
			// callback when complete). Same lifecycle pattern as
			// awaiting_approval — the pipeline scheduler returns now and
			// resumes when state changes externally.
			if spec.IsSelfHosted() {
				if err := e.st.QueueJobForExternalRunner(ctx, j.ID); err != nil {
					// Race or invalid state — fall through to in-process run.
					e.appendLog(ctx, j.ID, "system",
						fmt.Sprintf("==> WARN: failed to queue for external runner (%v); falling back to in-process", err))
				} else {
					e.appendLog(ctx, j.ID, "system",
						fmt.Sprintf("==> Queued for external runner (labels: %s)", strings.Join(spec.Labels(), ", ")))
					results <- struct {
						base   string
						status string
					}{base: baseName(j.Name), status: "awaiting_approval"}
					progress = true
					continue
				}
			}

			// Manual gate: when the workflow says `when: manual`, park the
			// job at status='manual_pending' and pause the pipeline. The
			// trigger endpoint flips status back to 'pending' and re-enqueues.
			// Same lifecycle as awaiting_approval / queued-external.
			//
			// We check the DB status too — re-entry after the trigger flip
			// must NOT re-park; the status_at_dispatch lookup distinguishes
			// "freshly created manual job" from "user triggered, re-running".
			if spec.IsManual() && j.Status != "running" && j.Status != "success" && j.Status != "failure" {
				if j.Status != "manual_pending" {
					_ = e.st.SetJobStatus(ctx, j.ID, "manual_pending")
				}
				e.appendLog(ctx, j.ID, "system", "==> Job parked: waiting for manual trigger")
				results <- struct {
					base   string
					status string
				}{base: baseName(j.Name), status: "awaiting_approval"}
				progress = true
				continue
			}

			launch(runUnit{j: j, spec: spec, combo: combo, envAll: env})
			progress = true
		}

		recordResult := func(r struct {
			base   string
			status string
		}) {
			completed++
			pendingByBase[r.base]--
			if r.status == "awaiting_approval" {
				awaitingApprovalSeen = true
				if statusByBase[r.base] == "" {
					statusByBase[r.base] = "awaiting_approval"
				}
				return
			}
			if pendingByBase[r.base] == 0 {
				if statusByBase[r.base] == "" {
					statusByBase[r.base] = r.status
				} else if r.status == "failure" {
					statusByBase[r.base] = "failure"
				}
			} else if r.status == "failure" {
				statusByBase[r.base] = "failure"
			}
		}
		if !progress {
			// Wait for at least one in-flight job to complete.
			select {
			case <-ctx.Done():
				return ctx.Err()
			case r := <-results:
				recordResult(r)
			}
			cycleGuard = 0
		} else {
			// Drain any completed results without blocking.
			drained := false
			for !drained {
				select {
				case r := <-results:
					recordResult(r)
				default:
					drained = true
				}
			}
			cycleGuard++
			if cycleGuard > 100 {
				return fmt.Errorf("ci: scheduler stuck (likely cyclic deps)")
			}
		}
	}

	// If any job parked itself for approval, the pipeline is suspended; the
	// approval API will re-Enqueue this pipelineID. Don't mark final status.
	if awaitingApprovalSeen {
		return e.st.UpdatePipelineStatus(context.Background(), pipelineID, "awaiting_approval")
	}

	overall := "success"
	for _, st := range statusByBase {
		if st != "success" {
			overall = "failure"
			break
		}
	}
	if ctx.Err() != nil {
		overall = "canceled"
	}
	if err := e.st.UpdatePipelineStatus(ctx, pipelineID, overall); err != nil {
		return err
	}

	// Fire the OnPipelineComplete hook. Drives auto-merge: the HTTP layer
	// wires this to scan armed PRs whose source-branch head matches the
	// pipeline's commit and trigger their pre-configured merge.
	if e.onPipelineComplete != nil {
		go e.onPipelineComplete(context.Background(), pipelineID, overall)
	}
	return nil
}

func baseName(full string) string {
	if i := strings.Index(full, " ("); i > 0 {
		return full[:i]
	}
	return full
}

func splitCSV(s string) []string {
	if s == "" {
		return nil
	}
	parts := strings.Split(s, ",")
	out := make([]string, 0, len(parts))
	for _, p := range parts {
		p = strings.TrimSpace(p)
		if p != "" {
			out = append(out, p)
		}
	}
	return out
}

func comboFromKey(key string) MatrixCombo {
	c := MatrixCombo{Key: key, Vars: map[string]string{}}
	for _, kv := range strings.Fields(key) {
		eq := strings.Index(kv, "=")
		if eq <= 0 {
			continue
		}
		c.Vars[kv[:eq]] = kv[eq+1:]
	}
	return c
}

func (e *Engine) runJob(ctx context.Context, work string, repo *store.Repo, pipeline *store.Pipeline, job *store.Job, spec Job, combo MatrixCombo, envAll map[string]string) string {
	// Enforce a hard wall-clock timeout per job. spec.timeout-minutes wins;
	// otherwise default to 60 min so a runaway job can't pin a worker forever.
	timeoutMins := spec.TimeoutMinutes
	if timeoutMins <= 0 {
		timeoutMins = 60
	}
	if timeoutMins > 24*60 {
		timeoutMins = 24 * 60 // cap at 24h
	}
	jobCtx, cancel := context.WithTimeout(ctx, time.Duration(timeoutMins)*time.Minute)
	defer cancel()
	ctx = jobCtx

	_ = e.st.UpdateJobStatus(ctx, job.ID, "running", 0)
	e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> Job %q starting (image=%s, mode=%s, timeout=%dm)", job.Name, job.Image, e.modeName(), timeoutMins))

	// GitHub-Actions-compat: if job has `environment: <name>`, auto-create a
	// Deployment row keyed to that env. The env must already exist (admin
	// configures it via /environments). State mirrors the job lifecycle.
	//
	// If the env has require_approval=true and no deployment row yet exists in
	// `in_progress` for this (pipeline, job), we park the job: write the
	// deployment in `pending`, set job status to `awaiting_approval`, return
	// the sentinel "awaiting_approval" status. The pipeline scheduler pauses
	// the pipeline; approval (POST /deployments/{id}/approve) re-enqueues it
	// and we re-enter this function with the deployment already approved.
	var deploymentID int64
	if envName := spec.EnvironmentName(); envName != "" {
		if env, err := e.st.GetEnvironment(ctx, repo.ID, envName); err == nil {
			// Re-entry case: a deployment for this job may already exist
			// (created on a prior runPipeline when approval was required). If
			// it's already approved we proceed; if still pending we parked it.
			existing := e.findExistingDeployment(ctx, pipeline.ID, env.ID)
			if existing != nil {
				switch existing.State {
				case "in_progress", "success":
					deploymentID = existing.ID
					e.appendLog(ctx, job.ID, "system",
						fmt.Sprintf("==> environment: %s (deployment #%d) — approved by %s", envName, deploymentID, existing.ApprovedByName))
				case "rejected":
					e.appendLog(ctx, job.ID, "system",
						fmt.Sprintf("==> environment: %s — rejected by %s", envName, existing.ApprovedByName))
					_ = e.st.UpdateJobStatus(ctx, job.ID, "failure", 1)
					return "failure"
				default:
					// Still `pending`. Park (no-op).
					return "awaiting_approval"
				}
			} else {
				initialState := "in_progress"
				if env.RequireApproval {
					initialState = "pending"
				}
				d, err := e.st.CreateDeployment(ctx, store.Deployment{
					RepoID:          repo.ID,
					EnvironmentID:   env.ID,
					EnvironmentName: env.Name,
					CommitSHA:       pipeline.CommitSHA,
					Branch:          strings.TrimPrefix(pipeline.Ref, "refs/heads/"),
					PipelineID:      pipeline.ID,
					State:           initialState,
					TriggeredByName: "ci",
					Description:     fmt.Sprintf("Triggered by CI job %q on commit %s", job.Name, pipeline.CommitSHA[:8]),
				})
				if err == nil {
					deploymentID = d.ID
					if env.RequireApproval {
						e.appendLog(ctx, job.ID, "system",
							fmt.Sprintf("==> environment: %s (deployment #%d) — WAITING FOR APPROVAL (worker released)", envName, deploymentID))
						_ = e.st.UpdateJobStatus(ctx, job.ID, "awaiting_approval", 0)
						return "awaiting_approval"
					}
					e.appendLog(ctx, job.ID, "system",
						fmt.Sprintf("==> environment: %s (deployment #%d)", envName, deploymentID))
				} else {
					e.appendLog(ctx, job.ID, "system",
						fmt.Sprintf("==> environment: %s (failed to create deployment: %v)", envName, err))
				}
			}
		} else {
			e.appendLog(ctx, job.ID, "system",
				fmt.Sprintf("==> WARNING: environment %q not configured for this repo — skipping deployment tracking. Configure it at /admin/<repo>/deployments.", envName))
		}
	}

	// Issue a per-job token for artifact uploads.
	tokBuf := make([]byte, 16)
	_, _ = rand.Read(tokBuf)
	jobToken := hex.EncodeToString(tokBuf)
	e.jobTokens.Store(job.ID, jobToken)
	defer e.jobTokens.Delete(job.ID)

	// Service containers: only in Docker mode. In exec mode we log a warning
	// and proceed; the workflow YAML stays portable but the dependency that
	// services would have provided is the user's problem to install on the
	// host. (Same model GitHub Actions enforces — services don't run when
	// using a self-hosted runner without docker.)
	var svcCtx *servicesContext
	jobNetwork := "" // "" means runStep falls back to --network=host
	jobAPIBase := e.apiBaseURL
	if len(spec.Services) > 0 {
		if e.useDocker {
			sc, err := e.setupServices(ctx, job.ID, spec.Services)
			if err != nil {
				e.appendLog(ctx, job.ID, "system", "==> services: setup failed: "+err.Error())
				_ = e.st.UpdateJobStatus(ctx, job.ID, "failure", 1)
				return "failure"
			}
			svcCtx = sc
			jobNetwork = sc.NetworkName
			defer func() { _ = e.teardownServices(context.Background(), job.ID, svcCtx) }()
			// Re-expose forged via host.docker.internal so jobs on the
			// services network can still hit the artifact-upload API. We
			// pass this rewritten URL down via jobEnv below.
			jobAPIBase = strings.Replace(jobAPIBase, "127.0.0.1", "host.docker.internal", 1)
			jobAPIBase = strings.Replace(jobAPIBase, "localhost", "host.docker.internal", 1)
			e.appendLog(ctx, job.ID, "system",
				"==> services: job network="+sc.NetworkName+", FORGED_API_BASE="+jobAPIBase)
		} else {
			e.appendLog(ctx, job.ID, "system",
				fmt.Sprintf("==> WARNING: this job declares %d service container(s) but runner is in exec mode — services SKIPPED", len(spec.Services)))
		}
	}

	jobEnv := map[string]string{
		"CI":                 "true",
		"FORGED":             "true",
		"FORGED_API_BASE":    jobAPIBase,
		"FORGED_REPO":        repo.OwnerUsername + "/" + repo.Name,
		"FORGED_PIPELINE_ID": fmt.Sprintf("%d", pipeline.ID),
		"FORGED_JOB_ID":      fmt.Sprintf("%d", job.ID),
		"FORGED_JOB_TOKEN":   jobToken,
		"FORGED_COMMIT":      pipeline.CommitSHA,
		"FORGED_REF":         pipeline.Ref,
	}
	for k, v := range envAll {
		jobEnv[k] = v
	}
	for k, v := range combo.Vars {
		jobEnv["MATRIX_"+strings.ToUpper(k)] = v
	}

	// Load decrypted CI secrets for this repo (if encryption key is configured).
	secrets := map[string]string{}
	if e.secretKey != nil {
		if vals, err := e.st.SecretValues(ctx, repo.ID, e.secretKey); err == nil {
			secrets = vals
		}
	}

	// Build the github context for ${{ github.* }} substitution.
	branch := strings.TrimPrefix(pipeline.Ref, "refs/heads/")
	ghc := GithubContext{
		EventName:  pipeline.Trigger,
		Ref:        pipeline.Ref,
		RefName:    branch,
		SHA:        pipeline.CommitSHA,
		Repository: repo.OwnerUsername + "/" + repo.Name,
		Actor:      "ci",
		RunID:      pipeline.ID,
		RunNumber:  pipeline.ID,
		Workflow:   pipeline.Workflow,
		Job:        job.Name,
	}

	// Pre-expand any `uses:` steps to inline composite steps.
	expanded := []Step{}
	for _, step := range spec.Steps {
		if step.Uses == "" {
			expanded = append(expanded, step)
			continue
		}
		// Try GitHub Actions translation first (e.g. actions/checkout@v4).
		if script, ok := TranslateUses(step.Uses, step.With); ok {
			expanded = append(expanded, Step{
				Name:             nonEmpty(step.Name, "uses: "+step.Uses),
				ID:               step.ID,
				Run:              script,
				Env:              step.Env,
				If:               step.If,
				WorkingDirectory: step.WorkingDirectory,
				ContinueOnError:  step.ContinueOnError,
			})
			continue
		}
		path := step.Uses
		if !strings.HasPrefix(path, "./") {
			e.appendLog(ctx, job.ID, "system", fmt.Sprintf("(uses: %s — not a recognized actions/* shim and not a ./local.yaml, skipped)", path))
			continue
		}
		full := filepath.Join(work, strings.TrimPrefix(path, "./"))
		body, err := os.ReadFile(full)
		if err != nil {
			e.appendLog(ctx, job.ID, "system", fmt.Sprintf("(uses: %s — read error: %v)", path, err))
			continue
		}
		comp, err := ParseComposite(body)
		if err != nil {
			e.appendLog(ctx, job.ID, "system", fmt.Sprintf("(uses: %s — parse error: %v)", path, err))
			continue
		}
		for _, cs := range comp.Steps {
			cs.Run = SubstInputs(cs.Run, comp.Inputs, step.With)
			cs.Name = SubstInputs(cs.Name, comp.Inputs, step.With)
			merged := map[string]string{}
			for k, v := range cs.Env {
				merged[k] = SubstInputs(v, comp.Inputs, step.With)
			}
			cs.Env = merged
			expanded = append(expanded, cs)
		}
	}

	exit := 0
	lastFailed := false
	for i, step := range expanded {
		if ctx.Err() != nil {
			break
		}
		stepName := SubstMatrix(step.Name, combo.Vars)
		if stepName == "" {
			stepName = fmt.Sprintf("step %d", i+1)
		}
		// Honor `if:` conditions before logging "skipped" so the user knows.
		if step.If != "" && !EvalIf(step.If, ghc, jobEnv, lastFailed) {
			e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> %s — skipped (if: %s)", stepName, step.If))
			continue
		}
		e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> %s", stepName))
		runScript := SubstMatrix(step.Run, combo.Vars)
		runScript = SubstSecrets(runScript, secrets)
		runScript = ApplyContext(runScript, ghc, jobEnv)
		if runScript == "" {
			e.appendLog(ctx, job.ID, "system", "(no run command, skipped)")
			continue
		}
		// `working-directory:` prefix.
		if step.WorkingDirectory != "" {
			runScript = fmt.Sprintf("cd %q\n%s", step.WorkingDirectory, runScript)
		}
		stepEnv := mergeEnv(jobEnv, step.Env, combo.Vars)
		for k, v := range stepEnv {
			stepEnv[k] = SubstSecrets(v, secrets)
			stepEnv[k] = ApplyContext(stepEnv[k], ghc, jobEnv)
		}
		var code int
		if e.runStepFn != nil {
			code = e.runStepFn(ctx, job.ID, work, job.Image, runScript, stepEnv, jobNetwork)
		} else {
			code = e.runStep(ctx, job.ID, work, job.Image, runScript, stepEnv, jobNetwork)
		}
		if code != 0 {
			lastFailed = true
			if step.ContinueOnError {
				e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> step exited %d, but continue-on-error=true", code))
				continue
			}
			exit = code
			e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> step exited %d, aborting job", code))
			break
		}
		lastFailed = false
	}
	status := "success"
	if exit != 0 {
		status = "failure"
	}
	if ctx.Err() != nil {
		if errors.Is(ctx.Err(), context.DeadlineExceeded) {
			status = "failure"
			e.appendLog(context.Background(), job.ID, "system", fmt.Sprintf("==> job exceeded timeout (%dm), killed", timeoutMins))
		} else {
			status = "canceled"
		}
	}
	// Use Background ctx for the final write — the job ctx may already be done.
	_ = e.st.UpdateJobStatus(context.Background(), job.ID, status, exit)
	// Mirror final status to the deployment row if any.
	if deploymentID > 0 {
		depState := "success"
		if status != "success" {
			depState = "failed"
		}
		_ = e.st.UpdateDeploymentState(context.Background(), deploymentID, depState, "")
	}
	e.appendLog(context.Background(), job.ID, "system", fmt.Sprintf("==> Job %q finished: %s (exit=%d)", job.Name, status, exit))

	// Fire the OnJobFailure hook (best-effort, non-blocking). The HTTP layer
	// wires this to AI auto-diagnose when FORGED_AI_AUTO_DIAGNOSE_FAILURES is
	// set — see api_ai_diagnose_hook.go.
	if status == "failure" && e.onJobFailure != nil {
		pid := pipeline.ID
		jid := job.ID
		go e.onJobFailure(context.Background(), pid, jid)
	}

	e.closeSubs(job.ID)
	return status
}

func nonEmpty(a, b string) string {
	if a != "" {
		return a
	}
	return b
}

func mergeEnv(base map[string]string, overrides map[string]string, vars map[string]string) map[string]string {
	out := make(map[string]string, len(base)+len(overrides))
	for k, v := range base {
		out[k] = v
	}
	for k, v := range overrides {
		out[k] = SubstMatrix(v, vars)
	}
	return out
}

func (e *Engine) runStep(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string) int {
	var cmd *exec.Cmd
	if e.useDocker && image != "" {
		args := []string{"run", "--rm", "-i", "-v", work + ":/workspace", "-w", "/workspace"}
		if network != "" {
			// Job has service containers. Attach to the job-scoped bridge
			// network so the main container resolves services by name. The
			// host's forged API is reached via host.docker.internal — that
			// requires --add-host on linux runners. macOS auto-resolves it.
			args = append(args, "--network", network, "--add-host", "host.docker.internal:host-gateway")
		} else {
			// No services. Stay on --network=host so the job can reach forged
			// at FORGED_API_BASE without any extra plumbing — the existing
			// fast path, unchanged.
			args = append(args, "--network=host")
		}
		for k, v := range env {
			args = append(args, "-e", k+"="+v)
		}
		args = append(args, image, "sh", "-eu", "-c", script)
		cmd = exec.CommandContext(ctx, "docker", args...)
	} else {
		cmd = exec.CommandContext(ctx, "sh", "-eu", "-c", script)
		cmd.Dir = work
		cmd.Env = append(os.Environ(), envSlice(env)...)
	}
	stdout, _ := cmd.StdoutPipe()
	stderr, _ := cmd.StderrPipe()
	if err := cmd.Start(); err != nil {
		e.appendLog(ctx, jobID, "system", "start error: "+err.Error())
		return 1
	}
	var wg sync.WaitGroup
	wg.Add(2)
	go e.streamPipe(ctx, jobID, "stdout", stdout, &wg)
	go e.streamPipe(ctx, jobID, "stderr", stderr, &wg)
	err := cmd.Wait()
	wg.Wait()
	if err != nil {
		var exitErr *exec.ExitError
		if asExitError(err, &exitErr) {
			return exitErr.ExitCode()
		}
		e.appendLog(ctx, jobID, "system", "exec error: "+err.Error())
		return 1
	}
	return 0
}

func (e *Engine) streamPipe(ctx context.Context, jobID int64, stream string, r io.Reader, wg *sync.WaitGroup) {
	defer wg.Done()
	sc := bufio.NewScanner(r)
	sc.Buffer(make([]byte, 64*1024), 1024*1024)
	for sc.Scan() {
		e.appendLog(ctx, jobID, stream, sc.Text())
	}
}

func (e *Engine) appendLog(ctx context.Context, jobID int64, stream, line string) {
	seq := time.Now().UnixNano()
	// e.st is non-nil in production. The nil check here is purely so unit
	// tests can drive the engine's docker-helper paths (setupServices,
	// teardownServices, etc.) without a real database.
	if e.st != nil {
		_ = e.st.AppendJobLog(ctx, jobID, seq, stream, line)
	}
	e.publishLog(jobID, LogEvent{Seq: seq, Stream: stream, Line: line, Timestamp: time.Now().UTC()})
}

// --- log SSE pubsub ---

type LogEvent struct {
	Seq       int64     `json:"seq"`
	Stream    string    `json:"stream"`
	Line      string    `json:"line"`
	Timestamp time.Time `json:"timestamp"`
}

func (e *Engine) Subscribe(jobID int64) (<-chan LogEvent, func()) {
	ch := make(chan LogEvent, 64)
	subs, _ := e.subs.LoadOrStore(jobID, &subList{})
	list := subs.(*subList)
	list.mu.Lock()
	list.subs = append(list.subs, ch)
	list.mu.Unlock()
	cancel := func() {
		list.mu.Lock()
		for i, c := range list.subs {
			if c == ch {
				list.subs = append(list.subs[:i], list.subs[i+1:]...)
				close(ch)
				break
			}
		}
		list.mu.Unlock()
	}
	return ch, cancel
}

type subList struct {
	mu   sync.Mutex
	subs []chan LogEvent
}

func (e *Engine) publishLog(jobID int64, ev LogEvent) {
	v, ok := e.subs.Load(jobID)
	if !ok {
		return
	}
	list := v.(*subList)
	list.mu.Lock()
	defer list.mu.Unlock()
	for _, ch := range list.subs {
		select {
		case ch <- ev:
		default:
		}
	}
}

func (e *Engine) closeSubs(jobID int64) {
	v, ok := e.subs.Load(jobID)
	if !ok {
		return
	}
	list := v.(*subList)
	list.mu.Lock()
	defer list.mu.Unlock()
	for _, ch := range list.subs {
		close(ch)
	}
	list.subs = nil
	e.subs.Delete(jobID)
}

func (e *Engine) modeName() string {
	if e.useDocker {
		return "docker"
	}
	return "exec"
}

func mapRunsOn(runsOn string) string {
	switch runsOn {
	case "ubuntu-latest", "ubuntu-22.04", "ubuntu-24.04":
		return "ubuntu:24.04"
	case "alpine-latest", "alpine":
		return "alpine:3.20"
	case "":
		return "alpine:3.20"
	default:
		return runsOn
	}
}

func envSlice(m map[string]string) []string {
	out := make([]string, 0, len(m))
	for k, v := range m {
		out = append(out, k+"="+v)
	}
	return out
}

func asExitError(err error, target **exec.ExitError) bool {
	for e := err; e != nil; {
		if ex, ok := e.(*exec.ExitError); ok {
			*target = ex
			return true
		}
		type unwrapper interface{ Unwrap() error }
		uw, ok := e.(unwrapper)
		if !ok {
			break
		}
		e = uw.Unwrap()
	}
	return false
}

// findExistingDeployment returns the deployment for this (pipeline, env) if any,
// so re-runs of runJob (after approval) can resume rather than create a duplicate.
func (e *Engine) findExistingDeployment(ctx context.Context, pipelineID, envID int64) *store.Deployment {
	deps, err := e.st.ListDeploymentsByPipeline(ctx, pipelineID)
	if err != nil {
		return nil
	}
	for _, d := range deps {
		if d.EnvironmentID == envID {
			return d
		}
	}
	return nil
}
