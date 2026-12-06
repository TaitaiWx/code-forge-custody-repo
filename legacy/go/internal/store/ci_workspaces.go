package store

import (
	"context"
	"database/sql"
	"errors"
	"time"
)

// Workspace is the authoritative ownership boundary of a repository. Its
// owner is a top-level organization or a user's personal namespace.
type Workspace struct {
	ID      string `json:"id"`
	Kind    string `json:"kind"`
	OwnerID int64  `json:"owner_id"`
}

var ErrRepoWorkspaceBusy = errors.New("finish or cancel active CI pipelines before moving the repository to another workspace")

var ErrInvalidCIWorkspaceLimits = errors.New("pipeline_limit must be between 1 and 1024 and runner_job_limit between 1 and 4096")

type CIWorkspaceLimits struct {
	PipelineLimit  int `json:"pipeline_limit"`
	RunnerJobLimit int `json:"runner_job_limit"`
}

type CIWorkspaceCapacity struct {
	CIWorkspaceLimits
	ReservedPipelines int `json:"reserved_pipelines"`
	QueuedPipelines   int `json:"queued_pipelines"`
	RunningRunnerJobs int `json:"running_runner_jobs"`
	QueuedRunnerJobs  int `json:"queued_runner_jobs"`
}

const rootOrganizationWorkspace = `FROM namespace_workspaces
	WHERE kind = 'organization' AND namespace_id = ? AND namespace_id = owner_id`

// GetOrgCICapacity reports the capacity and current usage of a root organization
// and its descendants. It uses the primary so newly changed limits are visible.
func (s *Store) GetOrgCICapacity(ctx context.Context, orgID int64) (*CIWorkspaceCapacity, error) {
	const query = `WITH workspace AS (SELECT workspace_id ` + rootOrganizationWorkspace + `),
		 local_repos AS (
		   SELECT r.id, r.deleted_at
		   FROM workspace w JOIN repository_workspaces rw ON rw.workspace_id = w.workspace_id
		   JOIN repos r ON r.id = rw.repo_id
		 ), pipeline_usage AS (
		   SELECT COUNT(CASE WHEN p.dispatch_until > 0 THEN 1 END) AS reserved,
		          COUNT(CASE WHEN p.dispatch_until = 0 AND p.dispatch_ready = 1 THEN 1 END) AS queued
		   FROM local_repos r JOIN pipelines p ON p.repo_id = r.id
		   WHERE p.` + dispatchablePipeline + `
		 ), runner_usage AS (
		   SELECT COUNT(CASE WHEN j.status = 'running' AND j.runner_id IS NOT NULL THEN 1 END) AS running,
		          COUNT(CASE WHEN j.status = 'queued-external' AND r.deleted_at = ''
		                     AND p.` + dispatchablePipeline + ` THEN 1 END) AS queued
		   FROM local_repos r JOIN pipelines p ON p.repo_id = r.id JOIN jobs j ON j.pipeline_id = p.id
		   WHERE j.status IN ('running', 'queued-external')
		 )
		 SELECT COALESCE(settings.pipeline_limit, 4), COALESCE(settings.runner_job_limit, 16),
		        p.reserved, p.queued, j.running, j.queued
		 FROM workspace w LEFT JOIN ci_workspace_dispatch settings ON settings.workspace_id = w.workspace_id
		 CROSS JOIN pipeline_usage p CROSS JOIN runner_usage j`
	var capacity CIWorkspaceCapacity
	err := s.db.QueryRowContext(ctx, query, orgID).Scan(&capacity.PipelineLimit, &capacity.RunnerJobLimit,
		&capacity.ReservedPipelines, &capacity.QueuedPipelines, &capacity.RunningRunnerJobs, &capacity.QueuedRunnerJobs)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	return &capacity, nil
}

// SetOrgCICapacity changes the same settings row locked by dispatchers.
// Existing reservations survive a limit reduction and continue to completion.
func (s *Store) SetOrgCICapacity(ctx context.Context, orgID int64, limits CIWorkspaceLimits) error {
	if limits.PipelineLimit < 1 || limits.PipelineLimit > 1024 || limits.RunnerJobLimit < 1 || limits.RunnerJobLimit > 4096 {
		return ErrInvalidCIWorkspaceLimits
	}
	res, err := s.db.ExecContext(ctx, `INSERT INTO ci_workspace_dispatch (workspace_id, pipeline_limit, runner_job_limit)
		SELECT workspace_id, ?, ? `+rootOrganizationWorkspace+`
		ON CONFLICT(workspace_id) DO UPDATE SET pipeline_limit = excluded.pipeline_limit,
		                                       runner_job_limit = excluded.runner_job_limit`,
		limits.PipelineLimit, limits.RunnerJobLimit, orgID)
	if err != nil {
		return err
	}
	if n, err := res.RowsAffected(); err != nil {
		return err
	} else if n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) GetRepoWorkspace(ctx context.Context, repoID int64) (*Workspace, error) {
	var workspace Workspace
	err := s.readDB().QueryRowContext(ctx, `
		SELECT workspace_id, kind, owner_id FROM repository_workspaces WHERE repo_id = ?`, repoID).
		Scan(&workspace.ID, &workspace.Kind, &workspace.OwnerID)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	return &workspace, nil
}

// The queue settings row serializes all claims for one workspace. It is
// provisioned when a repository creates its first run or is transferred.
func ensureWorkspaceForRepo(ctx context.Context, tx *sql.Tx, repoID int64) error {
	_, err := tx.ExecContext(ctx, `
		INSERT INTO ci_workspace_dispatch (workspace_id)
		SELECT workspace_id FROM repository_workspaces WHERE repo_id = ?
		ON CONFLICT(workspace_id) DO NOTHING`, repoID)
	return err
}

func (s *Store) lockRepository(ctx context.Context, tx *sql.Tx, repoID int64) error {
	query := `UPDATE repos SET updated_at = updated_at WHERE id = ? RETURNING id`
	if s.isPostgres() {
		query = `SELECT id FROM repos WHERE id = ? FOR UPDATE`
	}
	var id int64
	err := tx.QueryRowContext(ctx, query, repoID).Scan(&id)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrNotFound
	}
	return err
}

const pendingDispatchAt = `((p.dispatch_until = 0 AND p.dispatch_ready = 1)
	OR (p.dispatch_until > 0 AND p.dispatch_until <= ?))`

const workspaceRunnablePipelines = ` FROM pipelines p JOIN repository_workspaces r ON r.repo_id = p.repo_id
	WHERE r.workspace_id = `

// A recovering pipeline can reclaim its own reservation. Other pipelines may
// use that capacity only after release or a terminal transition.
const pipelineWithinWorkspaceLimit = `(p.dispatch_until > 0 OR (SELECT COUNT(*)
	FROM pipelines active JOIN repository_workspaces owner ON owner.repo_id = active.repo_id
	WHERE owner.workspace_id = r.workspace_id AND active.dispatch_until > 0 AND active.` + dispatchablePipeline + `) < `

// lockDispatchWorkspace finds a workspace that has work and capacity. In
// PostgreSQL the per-workspace lock is held until claim commit; SQLite's
// first statement is a write so it acquires the single writer slot up front.
func (s *Store) lockDispatchWorkspace(ctx context.Context, tx *sql.Tx, now time.Time) (string, int, error) {
	choose := ` FROM ci_workspace_dispatch w
	WHERE EXISTS (SELECT 1` + workspaceRunnablePipelines + `w.workspace_id AND p.` + dispatchablePipeline + `
	  AND ` + goDispatchRunnerServices + `
	  AND ` + pendingDispatchAt + ` AND ` + pipelineWithinWorkspaceLimit + `w.pipeline_limit))
	ORDER BY w.last_pipeline_dispatch, w.workspace_id LIMIT 1`
	query := `
		UPDATE ci_workspace_dispatch SET last_pipeline_dispatch = last_pipeline_dispatch
		WHERE workspace_id = (SELECT w.workspace_id` + choose + `)
		RETURNING workspace_id, pipeline_limit`
	if s.isPostgres() {
		query = "SELECT w.workspace_id, w.pipeline_limit" + choose + " FOR UPDATE OF w SKIP LOCKED"
	}
	var workspace string
	var limit int
	err := tx.QueryRowContext(ctx, query, now.UnixMilli()).Scan(&workspace, &limit)
	if errors.Is(err, sql.ErrNoRows) {
		return "", 0, nil
	}
	return workspace, limit, err
}

const goDispatchRunnerServices = `length(p.commit_sha) <> 64 AND NOT EXISTS (
	SELECT 1 FROM jobs native_job WHERE native_job.pipeline_id = p.id AND native_job.runner_service_level > 0)`
