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
	"runtime"
	"sort"
	"strings"
	"sync"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

// ErrInvalidWorkflow distinguishes a bad workflow from a transient dispatch failure.
var ErrInvalidWorkflow = errors.New("invalid workflow")

type Engine struct {
	// st is the data-layer dependency. Typed as the narrow PipelineStore
	// interface (see contracts.go), not the concrete *store.Store, so the
	// engine can be unit-tested with a fake store and so the store package
	// can grow new methods without rebuilding CI. *store.Store satisfies
	// it via duck-typing — the compile-time check lives in contracts.go.
	st PipelineStore
	// git is the narrow GitService interface. `*git.Service`
	// satisfies it in production; tests pass a fake to exercise the
	// trigger / scheduler paths without a real git working tree.
	git            GitService
	workDir        string
	artifactDir    string
	workers        int
	useDocker      bool
	apiBaseURL     string
	secretKey      []byte // 32-byte AES-GCM key for decrypting CI secrets
	protectSecrets bool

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

	requireExternal bool
	dispatchWake    chan struct{}
	workerCtx       context.Context
	stopWorkers     context.CancelFunc
	wg              sync.WaitGroup

	cancels   sync.Map // pipelineID -> *pipelineCancellation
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
	Git                   GitService
	WorkDir               string
	ArtifactDir           string
	Workers               int
	UseDocker             bool
	RequireExternalRunner bool
	ProtectSecrets        bool
	APIBaseURL            string
	SecretKey             []byte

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
	if d.APIBaseURL == "" {
		d.APIBaseURL = "http://localhost:8080"
	}
	workerCtx, stopWorkers := context.WithCancel(context.Background())
	return &Engine{
		st:                 d.Store,
		git:                d.Git,
		workDir:            d.WorkDir,
		artifactDir:        d.ArtifactDir,
		workers:            d.Workers,
		useDocker:          d.UseDocker,
		requireExternal:    d.RequireExternalRunner,
		apiBaseURL:         d.APIBaseURL,
		secretKey:          d.SecretKey,
		protectSecrets:     d.ProtectSecrets,
		onJobFailure:       d.OnJobFailure,
		onPipelineComplete: d.OnPipelineComplete,
		dispatchWake:       make(chan struct{}, 1),
		workerCtx:          workerCtx,
		stopWorkers:        stopWorkers,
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
		Workers: e.workers, UseDocker: e.useDocker,
	}
	if e.st != nil {
		ctx, cancel := context.WithTimeout(context.Background(), time.Second)
		defer cancel()
		st.QueueDepth, _ = e.st.PipelineDispatchDepth(ctx)
	}
	e.cancels.Range(func(_, _ any) bool { st.ActiveCancels++; return true })
	e.jobTokens.Range(func(_, _ any) bool { st.IssuedTokens++; return true })
	return st
}

// TriggerManual is the workflow_dispatch entry point. Same as TriggerPush
// but tags the pipeline with trigger="manual" and the dispatcher username.
func (e *Engine) TriggerManual(ctx context.Context, repo *store.Repo, ref, commitSHA, dispatcher string) (int64, error) {
	return e.triggerWith(ctx, repo, ref, commitSHA, "manual", nil)
}

// TriggerScheduled is the cron entry point.
func (e *Engine) TriggerScheduled(ctx context.Context, repo *store.Repo, ref, commitSHA string) (int64, error) {
	return e.triggerWith(ctx, repo, ref, commitSHA, "schedule", nil)
}

// TriggerPush is called by the push hook. Loads workflow at commit, expands
// matrix, creates Pipeline + Jobs, and enqueues.
func (e *Engine) TriggerPush(ctx context.Context, repo *store.Repo, ref, commitSHA string) (int64, error) {
	return e.TriggerPushWithPaths(ctx, repo, ref, commitSHA, nil)
}

// TriggerPushWithPaths evaluates path filters against the same immutable ref
// update used by the Rust journal worker. Read the diff at most once.
func (e *Engine) TriggerPushWithPaths(ctx context.Context, repo *store.Repo, ref, commitSHA string, readPaths func() ([]string, error)) (int64, error) {
	if readPaths != nil {
		readPaths = sync.OnceValues(readPaths)
	}
	var pathsErr error
	id, err := e.triggerWith(ctx, repo, ref, commitSHA, "push", func(wf *Workflow) bool {
		match, err := workflowMatchesPush(wf, ref, readPaths)
		if err != nil {
			pathsErr = err
		}
		return match
	})
	if pathsErr != nil && (err == nil || errors.Is(err, ErrInvalidWorkflow)) {
		return id, fmt.Errorf("compare push workflow paths: %w", pathsErr)
	}
	return id, err
}

func (e *Engine) triggerWith(ctx context.Context, repo *store.Repo, ref, commitSHA, trigger string, predicate func(*Workflow) bool) (int64, error) {
	owner := repo.OwnerUsername
	name := repo.Name
	branch := strings.TrimPrefix(ref, "refs/heads/")
	if trigger != "schedule" && strings.HasPrefix(branch, "refs/") {
		branch = ref
	}

	candidates := CandidateWorkflowPaths(e.git.ListDir(owner, name, commitSHA, ".github/workflows"))
	var lastPipelineID int64
	var invalidWorkflow error
	for _, p := range candidates {
		data, err := e.git.Blob(owner, name, commitSHA, p)
		if err != nil {
			continue
		}
		wf, err := ParseWorkflow(data)
		if err != nil {
			slog.Warn("ci: parse workflow", "path", p, "err", err)
			invalidWorkflow = fmt.Errorf("%s: %w: %w", p, ErrInvalidWorkflow, err)
			continue
		}
		// Filter by trigger: if the workflow declares 'on:' and our trigger
		// isn't in it, skip. Empty/wildcard = run on all.
		if !workflowMatchesTrigger(wf, trigger) || (predicate != nil && !predicate(wf)) {
			continue
		}
		id, err := e.queueWorkflow(ctx, store.Pipeline{
			RepoID: repo.ID, CommitSHA: commitSHA, Ref: branch, Workflow: p, Trigger: trigger,
		}, wf, nil)
		if err != nil {
			return lastPipelineID, err
		}
		lastPipelineID = id
	}
	if lastPipelineID == 0 {
		return 0, invalidWorkflow
	}
	return lastPipelineID, nil
}

func (e *Engine) queueWorkflow(ctx context.Context, pipeline store.Pipeline, wf *Workflow, scheduledAt *time.Time) (int64, error) {
	names := make([]string, 0, len(wf.Jobs))
	for name := range wf.Jobs {
		names = append(names, name)
	}
	sort.Strings(names)
	var jobs []store.PendingPipelineJob
	for _, name := range names {
		job := wf.Jobs[name]
		needs := strings.Join(expandNeeds(job, wf), ",")
		for _, combo := range job.ExpandMatrix() {
			image := SubstMatrix(job.Image, combo.Vars)
			if image == "" {
				image = mapRunsOn(SubstMatrix(job.RunsOnString(), combo.Vars))
			}
			fullName := name
			if combo.Key != "" {
				fullName += " (" + combo.Key + ")"
			}
			jobs = append(jobs, store.PendingPipelineJob{
				Name: fullName, Image: image, Needs: needs, MatrixKey: combo.Key, Labels: strings.Join(job.Labels(), ","),
			})
		}
	}
	var id int64
	var err error
	if scheduledAt == nil {
		id, err = e.st.CreateQueuedPipeline(ctx, pipeline, jobs)
	} else {
		id, err = e.st.CreateScheduledPipeline(ctx, pipeline, jobs, *scheduledAt)
	}
	if id > 0 && err == nil {
		e.NotifyDispatch()
	}
	return id, err
}

// workflowMatchesTrigger checks the workflow's `on:` against the actual trigger.
// "push", "pull_request", "workflow_dispatch", "schedule" are recognized.
func workflowMatchesTrigger(wf *Workflow, trigger string) bool {
	triggers := wf.Triggers()
	if len(triggers) == 0 {
		return true
	}
	for _, t := range triggers {
		if t == trigger || t == "*" || t == "any" || (trigger == "manual" && t == "workflow_dispatch") {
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
	if old.Trigger == MergeQueueTrigger {
		return 0, errors.New("requeue the pull request to run merge queue checks again")
	}
	repo, err := e.st.GetRepoByID(ctx, old.RepoID)
	if err != nil {
		return 0, err
	}
	data, err := e.git.Blob(repo.OwnerUsername, repo.Name, old.CommitSHA, old.Workflow)
	if err != nil {
		return 0, err
	}
	workflow, err := ParseWorkflow(data)
	if err != nil {
		return 0, err
	}
	return e.queueWorkflow(ctx, *old, workflow, nil)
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

func (e *Engine) runPipeline(ctx context.Context, pipelineID int64) error {
	return e.runPipelineExecution(ctx, pipelineID, false)
}

func (e *Engine) runPipelineExecution(ctx context.Context, pipelineID int64, reclaim bool) error {
	pipeline, err := e.st.GetPipeline(ctx, pipelineID)
	if err != nil {
		return err
	}
	// Re-entry: a pipeline that was parked on `awaiting_approval` is allowed
	// back into the worker once the approval API re-enqueues it. Anything
	// else terminal (success/failure/canceled) is a no-op.
	if pipeline.Status == "running" && reclaim {
		if err := e.st.FailInterruptedPipelineJobs(ctx, pipelineID); err != nil {
			return err
		}
	} else if pipeline.Status != "pending" && pipeline.Status != "awaiting_approval" {
		return nil
	}
	if err := e.st.UpdatePipelineStatus(ctx, pipelineID, "running"); err != nil {
		return err
	}

	work, err := os.MkdirTemp(e.workDir, fmt.Sprintf("p%d-", pipelineID))
	if err != nil {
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

	var wfData []byte
	if pipeline.WorkflowSHA != "" {
		wfData, err = e.git.Blob(repo.OwnerUsername, repo.Name, pipeline.WorkflowSHA, pipeline.Workflow)
	} else {
		wfData, err = os.ReadFile(filepath.Join(work, pipeline.Workflow))
	}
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

	overall, err := e.scheduleJobs(ctx, work, repo, pipeline, wf, jobs)
	if err != nil {
		return err
	}
	if err := e.st.UpdatePipelineStatus(ctx, pipelineID, overall); err != nil {
		return err
	}
	if overall == "awaiting_approval" {
		return nil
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

func (e *Engine) runJob(ctx context.Context, work string, repo *store.Repo, pipeline *store.Pipeline, job *store.Job, spec Job, combo MatrixCombo, envAll map[string]string, deploymentID int64) (string, error) {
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

	if err := e.st.UpdateJobStatus(ctx, job.ID, "running", 0); err != nil {
		return "", err
	}
	e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> Job %q starting (image=%s, mode=%s, timeout=%dm)", job.Name, job.Image, e.modeName(), timeoutMins))
	failStart := func(message string) (string, error) {
		writeCtx, stop := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer stop()
		e.appendLog(writeCtx, job.ID, "system", message)
		e.closeSubs(job.ID)
		if err := e.st.UpdateJobStatus(writeCtx, job.ID, "failure", 1); err != nil {
			return "", err
		}
		if deploymentID > 0 {
			return "failure", e.st.UpdateDeploymentState(writeCtx, deploymentID, "failed", "")
		}
		return "failure", nil
	}
	expanded, err := resolveWorkspaceSteps(work, spec.Steps)
	if err != nil {
		return failStart("==> Invalid workflow steps: " + err.Error())
	}
	secrets, err := e.JobSecrets(ctx, repo, pipeline)
	if err != nil {
		return failStart("==> Could not load CI variables")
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
				return failStart("==> services: setup failed: " + err.Error())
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
	// Build the github context for ${{ github.* }} substitution.
	ghc := GithubContext{
		EventName:  pipeline.Trigger,
		Ref:        WorkflowGitHubRef(pipeline.Ref),
		RefName:    GitRefName(pipeline.Ref),
		SHA:        pipeline.CommitSHA,
		Repository: repo.OwnerUsername + "/" + repo.Name,
		Actor:      "ci",
		RunID:      pipeline.ID,
		RunNumber:  pipeline.ID,
		Workflow:   pipeline.Workflow,
		Job:        job.Name,
	}

	container := e.useDocker && job.Image != ""
	platform := runtime.GOOS + "/" + runtime.GOARCH
	if container {
		platform = "linux/" + runtime.GOARCH
	}
	cache, err := NewWorkflowCache(expanded, WorkflowCacheOptions{
		Workspace: work, BaseURL: e.apiBaseURL, Token: jobToken, Platform: platform,
		Image: job.Image, Trigger: pipeline.Trigger, Ref: pipeline.Ref,
	})
	cacheLog := func(line string) { e.appendLog(ctx, job.ID, "system", line) }
	if err != nil {
		cacheLog("Cache setup skipped: " + err.Error())
	}
	resolve := func(text string) string {
		return cache.ResolveOutput(ApplyContext(SubstSecrets(SubstMatrix(text, combo.Vars), secrets), ghc, jobEnv))
	}
	ResolveWorkflowEnvironment(jobEnv, envAll, resolve)
	for k, v := range combo.Vars {
		jobEnv["MATRIX_"+strings.ToUpper(k)] = v
	}
	if home := cache.Home(container); home != "" {
		jobEnv["HOME"] = home
	}

	exit := 0
	lastFailed := false
	var stepConditions StepConditions
	for i, step := range expanded {
		if ctx.Err() != nil {
			break
		}
		stepName := SubstMatrix(step.Name, combo.Vars)
		if stepName == "" {
			stepName = fmt.Sprintf("step %d", i+1)
		}
		// Honor `if:` conditions before logging "skipped" so the user knows.
		proceed, err := stepConditions.Evaluate(step, cache, ghc, jobEnv, lastFailed)
		if err != nil {
			return failStart(fmt.Sprintf("==> Step %d if: %v", i+1, err))
		}
		if !proceed {
			e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> %s — skipped by condition", stepName))
			continue
		}
		e.appendLog(ctx, job.ID, "system", fmt.Sprintf("==> %s", stepName))
		if IsWorkflowCache(step.Uses) {
			cache.Restore(ctx, step, resolve, cacheLog)
			lastFailed = false
			continue
		}
		runScript := resolve(step.Run)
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
			stepEnv[k] = cache.ResolveOutput(ApplyContext(stepEnv[k], ghc, jobEnv))
		}
		var code int
		if e.runStepFn != nil {
			code = e.runStepFn(ctx, job.ID, work, job.Image, runScript, stepEnv, jobNetwork)
		} else {
			code = e.runStep(ctx, job.ID, work, job.Image, runScript, stepEnv, jobNetwork, pipeline.Trigger != MergeQueueTrigger)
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
	writeCtx, cancelWrite := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
	defer cancelWrite()
	switch ctx.Err() {
	case context.DeadlineExceeded:
		status = "failure"
		e.appendLog(writeCtx, job.ID, "system", fmt.Sprintf("==> job exceeded timeout (%dm), killed", timeoutMins))
	case context.Canceled:
		// User cancellation is already durable. Shutdown or lease loss leaves
		// this attempt for recovery as an interrupted command.
		e.closeSubs(job.ID)
		return "", ctx.Err()
	}
	if err := e.st.UpdateJobStatus(writeCtx, job.ID, status, exit); err != nil {
		return "", err
	}
	if status == "success" {
		cache.Save(ctx, cacheLog)
	}
	if deploymentID > 0 {
		depState := "success"
		if status != "success" {
			depState = "failed"
		}
		if err := e.st.UpdateDeploymentState(writeCtx, deploymentID, depState, ""); err != nil {
			return "", err
		}
	}
	e.appendLog(writeCtx, job.ID, "system", fmt.Sprintf("==> Job %q finished: %s (exit=%d)", job.Name, status, exit))

	// Fire the OnJobFailure hook (best-effort, non-blocking). The HTTP layer
	// wires this to AI auto-diagnose when FORGED_AI_AUTO_DIAGNOSE_FAILURES is
	// set — see api_ai_diagnose_hook.go.
	if status == "failure" && e.onJobFailure != nil {
		pid := pipeline.ID
		jid := job.ID
		go e.onJobFailure(context.Background(), pid, jid)
	}

	e.closeSubs(job.ID)
	return status, nil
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

func (e *Engine) runStep(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string, inheritHostEnv bool) int {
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
		hostEnv := []string{"PATH=" + os.Getenv("PATH"), "HOME=" + work}
		if inheritHostEnv {
			hostEnv = os.Environ()
		}
		cmd.Env = append(hostEnv, envSlice(env)...)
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
		return "alpine:3.24"
	case "":
		return "alpine:3.24"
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
	return errors.As(err, target)
}

// findExistingDeployment returns the deployment for this (pipeline, env) if any,
// so re-runs of runJob (after approval) can resume rather than create a duplicate.
func (e *Engine) findExistingDeployment(ctx context.Context, pipelineID, envID int64) (*store.Deployment, error) {
	deps, err := e.st.ListDeploymentsByPipeline(ctx, pipelineID)
	if err != nil {
		return nil, err
	}
	for _, d := range deps {
		if d.EnvironmentID == envID {
			return d, nil
		}
	}
	return nil, nil
}
