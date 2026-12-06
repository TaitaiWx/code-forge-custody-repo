package ci

import (
	"context"
	"time"

	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
)

// GitService is the narrow git-layer contract the CI engine needs.
// `*git.Service` satisfies it implicitly; tests pass a fake. Pairs with
// the PipelineStore interface — together they let the entire CI engine
// be unit-tested without spinning up SQLite or running real `git`
// subprocesses.
type GitService interface {
	// Path returns the absolute on-disk path to a repo's .git directory.
	// Used by runPipeline to clone into a job's workspace.
	Path(owner, name string) string

	// Blob returns the raw bytes of a single file at `ref` (branch, tag,
	// or commit SHA). The engine reads workflow YAML this way.
	Blob(owner, name, ref, path string) ([]byte, error)

	// Branches returns every branch the repo has. The scheduler uses
	// this to walk repos looking for cron-triggered workflows.
	Branches(owner, name string) ([]gitsvc.Branch, error)
	BranchCommit(owner, name, branch string) (string, error)
	LastPathChange(ctx context.Context, owner, name, head, path string) (string, error)

	// ListDir lists filenames in `dir` at `ref`. The engine uses it to
	// enumerate `.github/workflows/` entries.
	ListDir(owner, name, ref, dir string) []string
}

// Compile-time assertion: *gitsvc.Service satisfies GitService.
var _ GitService = (*gitsvc.Service)(nil)

// PipelineStore is the data-layer contract that `internal/ci` needs. It
// exists so the engine can be tested (and reasoned about) without pulling
// in a concrete SQLite store implementation. `*store.Store` satisfies it
// implicitly via duck-typing; the var below is the compile-time check.
//
// Why this exists (architectural note):
//
// Phase 8 follow-up review surfaced that `internal/ci` was directly
// importing `*store.Store` and reaching into raw `DB()` for the
// scheduled_runs table. That tied CI to the concrete store, made the
// engine impossible to unit-test without spinning SQLite up per test,
// and meant any change to the store package risked rebuilding/relinking
// the entire CI engine.
//
// Important: we still pass `*store.Repo` / `*store.Job` / etc. as DTOs
// (no behavior, just data). Moving those into a shared `internal/types`
// package would complete the decoupling, but it's a separate refactor
// that touches every package — out of scope for this change.
type PipelineStore interface {
	// ---- Pipeline lifecycle ----------------------------------------------
	GetPipeline(ctx context.Context, id int64) (*store.Pipeline, error)
	UpdatePipelineStatus(ctx context.Context, id int64, status string) error
	CreateQueuedPipeline(ctx context.Context, pipeline store.Pipeline, jobs []store.PendingPipelineJob) (int64, error)
	CreateScheduledPipeline(ctx context.Context, pipeline store.Pipeline, jobs []store.PendingPipelineJob, at time.Time) (int64, error)
	RequestPipelineDispatch(ctx context.Context, id int64) error
	ClaimPipelineDispatch(ctx context.Context, token string, now time.Time, lease time.Duration) (int64, error)
	RenewPipelineDispatch(ctx context.Context, id int64, token string, now time.Time, lease time.Duration) (bool, error)
	ReleasePipelineDispatch(ctx context.Context, id int64, token string, retry bool) error
	PipelineDispatchDepth(ctx context.Context) (int, error)
	FailInterruptedPipelineJobs(ctx context.Context, id int64) error
	FailPipelineDispatch(ctx context.Context, id int64) error
	CancelPipeline(ctx context.Context, id int64) error

	// ---- Job lifecycle ---------------------------------------------------
	ListJobs(ctx context.Context, pipelineID int64) ([]*store.Job, error)
	SetJobStatus(ctx context.Context, id int64, status string) error
	UpdateJobStatus(ctx context.Context, id int64, status string, exitCode int) error
	AppendJobLog(ctx context.Context, jobID, seq int64, stream, line string) error
	QueueJobForExternalRunner(ctx context.Context, jobID int64, deploymentID ...int64) error

	// ---- Repo + secrets + environment -----------------------------------
	GetRepoByID(ctx context.Context, id int64) (*store.Repo, error)
	MatchProtection(ctx context.Context, repoID int64, branch string) (*store.Protection, error)
	SecretValues(ctx context.Context, repoID int64, key []byte) (map[string]string, error)
	GetEnvironment(ctx context.Context, repoID int64, name string) (*store.Environment, error)

	// ---- Deployment lifecycle -------------------------------------------
	CreateDeployment(ctx context.Context, d store.Deployment) (*store.Deployment, error)
	UpdateDeploymentState(ctx context.Context, id int64, state, logURL string) error
	ListDeploymentsByPipeline(ctx context.Context, pipelineID int64) ([]*store.Deployment, error)

	// ---- Scheduler (cron) ------------------------------------------------
	ListCISchedulableRepos(ctx context.Context) ([]*store.Repo, error)
	ScheduleCheckpoint(ctx context.Context, repoID int64, workflow, configuration string) (time.Time, error)
	AdvanceScheduleCheckpoint(ctx context.Context, repoID int64, workflow, configuration string, checked time.Time) error
}

// Compile-time assertion: *store.Store satisfies PipelineStore. If a
// future change to store.go drops a method or changes a signature, this
// line fails to compile and the contract drift surfaces immediately —
// not at runtime, not in production.
var _ PipelineStore = (*store.Store)(nil)
