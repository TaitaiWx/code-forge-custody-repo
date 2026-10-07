package ci

import (
	"context"
	"os"
	"path/filepath"
	"sync"
	"testing"
	"time"
)

// Engine-integration tests that drive runPipeline through its full state
// machine. Subprocess injection points (preparePipelineWorkspace + runStepFn)
// keep these tests hermetic: no git binary, no docker, no sh subshell.
// What we DO get is real:
//   - The Engine's worker goroutine loop
//   - The Store fake's transitions (CreatePipeline → running → success/failure)
//   - Dependency-aware job scheduling (needs)
//   - matrix expansion combined with execution
//
// Together this raises confidence that runPipeline's orchestration logic
// stays correct under any future refactor.

// installWorkflow writes the YAML at <workDir>/<workflowPath>. The fake
// `preparePipelineWorkspace` hook calls this so the real
// `os.ReadFile(filepath.Join(work, pipeline.Workflow))` succeeds.
func installWorkflow(workDir, workflowPath, body string) error {
	dst := filepath.Join(workDir, workflowPath)
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	return os.WriteFile(dst, []byte(body), 0o644)
}

// newRunPipelineEngine builds an Engine wired to fake store + fake git +
// the two test hooks. Workers stay un-Started; the test drives runPipeline
// directly.
func newRunPipelineEngine(t *testing.T) (*Engine, *fakeStore) {
	t.Helper()
	fs := newFakeStore()
	fg := newFakeGit()
	e := New(Deps{
		Store:   fs,
		Git:     fg,
		WorkDir: t.TempDir(),
		Workers: 1,
	})
	return e, fs
}

// waitFor polls until cond returns true or timeout elapses.
func waitFor(t *testing.T, msg string, cond func() bool) {
	t.Helper()
	deadline := time.Now().Add(3 * time.Second)
	for time.Now().Before(deadline) {
		if cond() {
			return
		}
		time.Sleep(10 * time.Millisecond)
	}
	t.Fatalf("waitFor timeout: %s", msg)
}

// ---- success path: single-step pipeline goes pending → running → success

const oneStepSuccess = `name: ci
on: push
jobs:
  build:
    image: alpine
    steps:
      - run: echo hi
`

func TestRunPipeline_HappyPath_SuccessTransitions(t *testing.T) {
	e, fs := newRunPipelineEngine(t)
	fs.seedRepo(1, "alice", "r", "main")

	// Hook: provide workflow file in the work dir; steps return 0 (success).
	e.preparePipelineWorkspace = func(ctx context.Context, repoPath, workDir, sha, wf string) error {
		return installWorkflow(workDir, wf, oneStepSuccess)
	}
	e.runStepFn = func(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string) int {
		return 0
	}

	// Seed pipeline + matching job through the fake store.
	p, _ := fs.CreatePipeline(context.Background(), 1, "sha1", "main", "wf.yml", "push")
	fs.CreateJobFull(context.Background(), p.ID, "build", "alpine", "", "", "")

	if err := e.runPipeline(context.Background(), p.ID); err != nil {
		t.Fatalf("runPipeline: %v", err)
	}

	got, _ := fs.GetPipeline(context.Background(), p.ID)
	if got.Status != "success" {
		t.Errorf("final pipeline status: want 'success', got %q", got.Status)
	}
	// Status sequence in audit: running before success.
	var running, success int
	for i, evt := range fs.log {
		if evt == "UpdatePipelineStatus:running" {
			running = i
		}
		if evt == "UpdatePipelineStatus:success" {
			success = i
		}
	}
	if running >= success {
		t.Errorf("running should come before success in audit: %v", fs.log)
	}
}

// ---- failure path: step returns non-zero, pipeline becomes failure

func TestRunPipeline_StepFails_PipelineFails(t *testing.T) {
	e, fs := newRunPipelineEngine(t)
	fs.seedRepo(1, "alice", "r", "main")
	e.preparePipelineWorkspace = func(ctx context.Context, repoPath, workDir, sha, wf string) error {
		return installWorkflow(workDir, wf, oneStepSuccess)
	}
	e.runStepFn = func(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string) int {
		return 1
	}

	p, _ := fs.CreatePipeline(context.Background(), 1, "sha", "main", "wf.yml", "push")
	fs.CreateJobFull(context.Background(), p.ID, "build", "alpine", "", "", "")

	_ = e.runPipeline(context.Background(), p.ID)
	got, _ := fs.GetPipeline(context.Background(), p.ID)
	if got.Status != "failure" {
		t.Errorf("expected pipeline failure, got %q", got.Status)
	}
}

// ---- needs dependency: jobB waits for jobA; if A fails, B is canceled

const aThenB = `name: ci
on: push
jobs:
  a:
    image: alpine
    steps:
      - run: echo a
  b:
    image: alpine
    needs: [a]
    steps:
      - run: echo b
`

// Cover for the deadlock that round-11 found: when job A fails and job B
// has `needs: [A]`, runPipeline used to block forever on the results
// channel because canLaunch(B) returned false on a not-success dep and
// the dep-failed → cancel branch never ran. Fixed by loosening canLaunch
// to gate on "deps finished" rather than "deps succeeded" — the inner
// branch now correctly cancels B.
func TestRunPipeline_Needs_AFailsBCanceled(t *testing.T) {
	e, fs := newRunPipelineEngine(t)
	fs.seedRepo(1, "alice", "r", "main")
	e.preparePipelineWorkspace = func(ctx context.Context, repoPath, workDir, sha, wf string) error {
		return installWorkflow(workDir, wf, aThenB)
	}
	e.runStepFn = func(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string) int {
		return 1 // every step fails
	}

	p, _ := fs.CreatePipeline(context.Background(), 1, "sha", "main", "wf.yml", "push")
	jaID, _ := fs.CreateJobFull(context.Background(), p.ID, "a", "alpine", "", "", "")
	jbID, _ := fs.CreateJobFull(context.Background(), p.ID, "b", "alpine", "a", "", "")

	// With a 3-second deadline so a regression to the deadlock fails
	// fast rather than hanging the test runner.
	ctx, cancel := context.WithTimeout(context.Background(), 3*time.Second)
	defer cancel()
	_ = e.runPipeline(ctx, p.ID)

	jobs, _ := fs.ListJobs(context.Background(), p.ID)
	var aStatus, bStatus string
	for _, j := range jobs {
		switch j.ID {
		case jaID:
			aStatus = j.Status
		case jbID:
			bStatus = j.Status
		}
	}
	if aStatus != "failure" {
		t.Errorf("job a: want 'failure', got %q", aStatus)
	}
	if bStatus != "canceled" {
		t.Errorf("job b: want 'canceled' (dep failed), got %q", bStatus)
	}
	final, _ := fs.GetPipeline(context.Background(), p.ID)
	if final.Status != "failure" {
		t.Errorf("pipeline status: want 'failure', got %q", final.Status)
	}
}

// ---- matrix expansion meets execution: 2 combos → 2 jobs run

const matrixWorkflow2 = `name: ci
on: push
jobs:
  test:
    image: alpine
    strategy:
      matrix:
        os: [linux, alpine]
    steps:
      - run: echo ${{ matrix.os }}
`

func TestRunPipeline_MatrixJobsBothRun(t *testing.T) {
	e, fs := newRunPipelineEngine(t)
	fs.seedRepo(1, "alice", "r", "main")
	e.preparePipelineWorkspace = func(ctx context.Context, repoPath, workDir, sha, wf string) error {
		return installWorkflow(workDir, wf, matrixWorkflow2)
	}
	var executed int
	var mu sync.Mutex
	e.runStepFn = func(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string) int {
		mu.Lock()
		executed++
		mu.Unlock()
		return 0
	}

	p, _ := fs.CreatePipeline(context.Background(), 1, "sha", "main", "wf.yml", "push")
	// Pre-create the two matrix-expanded jobs as the trigger path would.
	fs.CreateJobFull(context.Background(), p.ID, "test (os=alpine)", "alpine", "", "os=alpine", "")
	fs.CreateJobFull(context.Background(), p.ID, "test (os=linux)", "alpine", "", "os=linux", "")

	if err := e.runPipeline(context.Background(), p.ID); err != nil {
		t.Fatalf("runPipeline: %v", err)
	}

	mu.Lock()
	defer mu.Unlock()
	if executed != 2 {
		t.Errorf("matrix execution count: want 2, got %d", executed)
	}

	got, _ := fs.GetPipeline(context.Background(), p.ID)
	if got.Status != "success" {
		t.Errorf("pipeline status: want success, got %q", got.Status)
	}
}

// ---- early-exit: pipeline with no jobs ends up in "success" (vacuous)

const emptyJobs = `name: ci
on: push
jobs:
  empty:
    image: alpine
    steps:
      - run: ":"
`

// Vacuously: if there are no real jobs to run (because the trigger path
// already pre-populated nothing), runPipeline must still terminate with
// a definite status. Pin that contract.
func TestRunPipeline_AlreadyTerminal_NoOp(t *testing.T) {
	e, fs := newRunPipelineEngine(t)
	fs.seedRepo(1, "alice", "r", "main")
	e.preparePipelineWorkspace = func(ctx context.Context, repoPath, workDir, sha, wf string) error {
		return installWorkflow(workDir, wf, emptyJobs)
	}
	p, _ := fs.CreatePipeline(context.Background(), 1, "sha", "main", "wf.yml", "push")
	// Manually set the pipeline to "success" (simulating re-entry on an
	// already-finished pipeline). runPipeline should detect terminal
	// state and return cleanly.
	fs.UpdatePipelineStatus(context.Background(), p.ID, "success")

	if err := e.runPipeline(context.Background(), p.ID); err != nil {
		t.Errorf("runPipeline on terminal pipeline: %v", err)
	}
	// Status should remain "success" — not be flipped to "running".
	got, _ := fs.GetPipeline(context.Background(), p.ID)
	if got.Status != "success" {
		t.Errorf("terminal pipeline mutated: status=%q", got.Status)
	}
}

// ---- preparePipelineWorkspace error short-circuits before any step runs

func TestRunPipeline_PrepareErrorAbortsBeforeAnyStep(t *testing.T) {
	e, fs := newRunPipelineEngine(t)
	fs.seedRepo(1, "alice", "r", "main")
	prepareErr := os.ErrPermission
	e.preparePipelineWorkspace = func(ctx context.Context, repoPath, workDir, sha, wf string) error {
		return prepareErr
	}
	var stepCalls int
	e.runStepFn = func(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string) int {
		stepCalls++
		return 0
	}

	p, _ := fs.CreatePipeline(context.Background(), 1, "sha", "main", "wf.yml", "push")
	fs.CreateJobFull(context.Background(), p.ID, "build", "alpine", "", "", "")

	err := e.runPipeline(context.Background(), p.ID)
	if err == nil {
		t.Error("expected error when prepare hook fails")
	}
	if stepCalls != 0 {
		t.Errorf("step ran despite prepare failure: %d calls", stepCalls)
	}
}

// ---- via the worker goroutine: Enqueue → Start → completes

func TestRunPipeline_ViaWorkerEnqueue(t *testing.T) {
	e, fs := newRunPipelineEngine(t)
	fs.seedRepo(1, "alice", "r", "main")
	e.preparePipelineWorkspace = func(ctx context.Context, repoPath, workDir, sha, wf string) error {
		return installWorkflow(workDir, wf, oneStepSuccess)
	}
	e.runStepFn = func(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string) int {
		return 0
	}

	// Done callback fires when the engine finishes a pipeline.
	done := make(chan int64, 1)
	e.onPipelineComplete = func(ctx context.Context, pipelineID int64, status string) {
		done <- pipelineID
	}

	p, _ := fs.CreatePipeline(context.Background(), 1, "sha", "main", "wf.yml", "push")
	fs.CreateJobFull(context.Background(), p.ID, "build", "alpine", "", "", "")

	e.Start()
	defer e.Stop()
	e.Enqueue(p.ID)

	select {
	case got := <-done:
		if got != p.ID {
			t.Errorf("completion fired for wrong pipeline: got %d, want %d", got, p.ID)
		}
	case <-time.After(3 * time.Second):
		t.Fatal("pipeline never completed via worker (3s timeout)")
	}

	final, _ := fs.GetPipeline(context.Background(), p.ID)
	if final.Status != "success" {
		t.Errorf("via-worker final status: %q", final.Status)
	}
}

// ---- Cancel: an enqueued pipeline can be canceled mid-step

// Cancel propagates the context cancellation into the step hook.
//
// Note: as currently implemented, runPipeline returns `ctx.Err()` to the
// worker on cancellation but does NOT update the pipeline row to
// "canceled" — that's left to whoever invokes Cancel (typically the HTTP
// handler that records the cancel intent separately). The contract this
// test pins is the propagation: the runStep hook's ctx must become Done
// once Cancel is called.
func TestRunPipeline_CancelPropagatesToStepCtx(t *testing.T) {
	e, fs := newRunPipelineEngine(t)
	fs.seedRepo(1, "alice", "r", "main")
	e.preparePipelineWorkspace = func(ctx context.Context, repoPath, workDir, sha, wf string) error {
		return installWorkflow(workDir, wf, oneStepSuccess)
	}
	stepCtxDone := make(chan struct{}, 1)
	e.runStepFn = func(ctx context.Context, jobID int64, work, image, script string, env map[string]string, network string) int {
		<-ctx.Done()
		stepCtxDone <- struct{}{}
		return 1
	}

	p, _ := fs.CreatePipeline(context.Background(), 1, "sha", "main", "wf.yml", "push")
	fs.CreateJobFull(context.Background(), p.ID, "build", "alpine", "", "", "")

	e.Start()
	defer e.Stop()
	e.Enqueue(p.ID)
	// Let the worker pick up the job and reach our hook.
	time.Sleep(100 * time.Millisecond)
	e.Cancel(p.ID)

	select {
	case <-stepCtxDone:
		// Pass — Cancel propagated through to the step ctx.
	case <-time.After(2 * time.Second):
		t.Fatal("Cancel did not propagate to step ctx within 2s")
	}
}
