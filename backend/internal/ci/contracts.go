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
//
// Only 4 methods are needed today. Adding new ones means updating this
// contract (intentional friction — keeps the surface visible).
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
// This interface narrows the dependency to **exactly the 18 methods CI
// uses**. The store package can change anything else without affecting
// CI. New CI features that need new store methods must add them here
// first — the contract is now visible.
//
// Important: we still pass `*store.Repo` / `*store.Job` / etc. as DTOs
// (no behavior, just data). Moving those into a shared `internal/types`
// package would complete the decoupling, but it's a separate refactor
// that touches every package — out of scope for this change.
type PipelineStore interface {
	// ---- Pipeline lifecycle ----------------------------------------------
	CreatePipeline(ctx context.Context, repoID int64, commitSHA, ref, workflow, trigger string) (*store.Pipeline, error)
	GetPipeline(ctx context.Context, id int64) (*store.Pipeline, error)
	UpdatePipelineStatus(ctx context.Context, id int64, status string) error

	// ---- Job lifecycle ---------------------------------------------------
	CreateJobFull(ctx context.Context, pipelineID int64, name, image, needs, matrixKey, labelsCSV string) (int64, error)
	ListJobs(ctx context.Context, pipelineID int64) ([]*store.Job, error)
	SetJobStatus(ctx context.Context, id int64, status string) error
	UpdateJobStatus(ctx context.Context, id int64, status string, exitCode int) error
	AppendJobLog(ctx context.Context, jobID, seq int64, stream, line string) error
	QueueJobForExternalRunner(ctx context.Context, jobID int64) error

	// ---- Repo + secrets + environment -----------------------------------
	GetRepoByID(ctx context.Context, id int64) (*store.Repo, error)
	SecretValues(ctx context.Context, repoID int64, key []byte) (map[string]string, error)
	GetEnvironment(ctx context.Context, repoID int64, name string) (*store.Environment, error)

	// ---- Deployment lifecycle -------------------------------------------
	CreateDeployment(ctx context.Context, d store.Deployment) (*store.Deployment, error)
	UpdateDeploymentState(ctx context.Context, id int64, state, logURL string) error
	ListDeploymentsByPipeline(ctx context.Context, pipelineID int64) ([]*store.Deployment, error)

	// ---- Scheduler (cron) ------------------------------------------------
	ListUsers(ctx context.Context) ([]*store.User, error)
	ListReposByOwner(ctx context.Context, ownerID int64) ([]*store.Repo, error)
	GetScheduledRunLastAt(ctx context.Context, repoID int64, schedule string) (time.Time, error)
	UpsertScheduledRunLastAt(ctx context.Context, repoID int64, schedule string, t time.Time) error
}

// Compile-time assertion: *store.Store satisfies PipelineStore. If a
// future change to store.go drops a method or changes a signature, this
// line fails to compile and the contract drift surfaces immediately —
// not at runtime, not in production.
var _ PipelineStore = (*store.Store)(nil)
