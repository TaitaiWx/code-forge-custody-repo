package store

import (
	"context"
	"database/sql"
	"errors"
	"time"
)

const dispatchablePipeline = "status IN ('pending', 'running', 'awaiting_approval')"

type PendingPipelineJob struct {
	Name, Image, Needs, MatrixKey, Labels string
}

// CreateQueuedPipeline commits the resolved jobs and queue entry together.
func (s *Store) CreateQueuedPipeline(ctx context.Context, pipeline Pipeline, jobs []PendingPipelineJob) (int64, error) {
	return s.createQueuedPipeline(ctx, pipeline, jobs, nil)
}

// CreateScheduledPipeline accepts at most one run of each workflow per UTC
// minute across all scheduler replicas. The marker and run commit together.
func (s *Store) CreateScheduledPipeline(ctx context.Context, pipeline Pipeline, jobs []PendingPipelineJob, at time.Time) (int64, error) {
	return s.createQueuedPipeline(ctx, pipeline, jobs, &at)
}

func (s *Store) createQueuedPipeline(ctx context.Context, pipeline Pipeline, jobs []PendingPipelineJob, at *time.Time) (int64, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer func() { _ = tx.Rollback() }()
	if err := s.lockRepository(ctx, tx, pipeline.RepoID); err != nil {
		return 0, err
	}
	if err := ensureWorkspaceForRepo(ctx, tx, pipeline.RepoID); err != nil {
		return 0, err
	}
	if at != nil {
		var marker string
		err := tx.QueryRowContext(ctx, `
			INSERT INTO scheduled_runs (repo_id, schedule, last_at) VALUES (?, ?, ?)
			ON CONFLICT (repo_id, schedule) DO UPDATE SET last_at = excluded.last_at
			WHERE scheduled_runs.last_at < excluded.last_at RETURNING last_at`,
			pipeline.RepoID, "workflow:"+pipeline.Workflow, at.UTC().Truncate(time.Minute).Format(time.RFC3339)).Scan(&marker)
		if errors.Is(err, sql.ErrNoRows) {
			return 0, nil
		}
		if err != nil {
			return 0, err
		}
	}
	id, err := insertID(ctx, tx, `
		INSERT INTO pipelines (repo_id, commit_sha, ref, workflow, status, trigger, created_at, dispatch_ready, push_event_key, workflow_sha)
		VALUES (?, ?, ?, ?, 'pending', ?, ?, 1, ?, ?) ON CONFLICT(push_event_key) DO NOTHING`,
		pipeline.RepoID, pipeline.CommitSHA, pipeline.Ref, pipeline.Workflow, pipeline.Trigger, nowUTC(),
		pushEventKey(ctx, pipeline.Trigger+"\x00"+pipeline.Workflow), pipeline.WorkflowSHA)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	if err != nil {
		return 0, err
	}
	for _, job := range jobs {
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO jobs (pipeline_id, name, image, needs, matrix_key, labels)
			VALUES (?, ?, ?, ?, ?, ?)`, id, job.Name, job.Image, job.Needs, job.MatrixKey, job.Labels); err != nil {
			return 0, err
		}
	}
	if pipeline.MergeQueueEntryID != 0 {
		result, err := tx.ExecContext(ctx, `UPDATE merge_queue_entries SET pipeline_id = ?
			WHERE id = ? AND repo_id = ? AND candidate_sha = ? AND base_sha = ? AND workflow = ?
			AND status = 'checking' AND pipeline_id IS NULL`, id, pipeline.MergeQueueEntryID, pipeline.RepoID,
			pipeline.CommitSHA, pipeline.WorkflowSHA, pipeline.Workflow)
		if err != nil {
			return 0, err
		}
		n, err := result.RowsAffected()
		if err != nil {
			return 0, err
		}
		if n != 1 {
			return 0, ErrNotFound
		}
	}
	return id, tx.Commit()
}

func (s *Store) ListCISchedulableRepos(ctx context.Context) ([]*Repo, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username), r.org_id, r.name, r.description,
		       r.is_private, r.is_archived, r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM repos r
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE r.deleted_at = '' AND r.is_archived = 0
		ORDER BY r.id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var repos []*Repo
	for rows.Next() {
		repo, err := scanRepo(rows)
		if err != nil {
			return nil, err
		}
		repos = append(repos, repo)
	}
	return repos, rows.Err()
}

func (s *Store) RequestPipelineDispatch(ctx context.Context, pipelineID int64) error {
	_, err := s.db.ExecContext(ctx, requestPipelineDispatchSQL, pipelineID)
	return err
}

const requestPipelineDispatchSQL = "UPDATE pipelines SET dispatch_ready = 1 WHERE id = ? AND " + dispatchablePipeline

func markPipelineDispatch(ctx context.Context, tx *sql.Tx, pipelineID int64) error {
	_, err := tx.ExecContext(ctx, requestPipelineDispatchSQL, pipelineID)
	return err
}

// ClaimPipelineDispatch returns zero when there is no work. Each successful
// claim consumes the current wake. Events arriving while owned set it again.
func (s *Store) ClaimPipelineDispatch(ctx context.Context, token string, now time.Time, lease time.Duration) (int64, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer func() { _ = tx.Rollback() }()
	workspace, limit, err := s.lockDispatchWorkspace(ctx, tx, now)
	if err != nil || workspace == "" {
		return 0, err
	}
	candidate := `SELECT p.id` + workspaceRunnablePipelines + `? AND p.` + dispatchablePipeline + `
		AND ` + goDispatchRunnerServices + `
		AND ` + pendingDispatchAt + ` AND ` + pipelineWithinWorkspaceLimit + `?)
		ORDER BY p.id LIMIT 1`
	if s.isPostgres() {
		candidate += " FOR UPDATE OF p SKIP LOCKED"
	}
	var id int64
	// Recheck capacity in a new statement after locking the workspace.
	// Its snapshot now includes any earlier claimant that just committed.
	err = tx.QueryRowContext(ctx, `
		UPDATE pipelines SET dispatch_ready = 0, dispatch_token = ?, dispatch_until = ?
		WHERE id = (`+candidate+`)
		RETURNING id`, token, now.Add(lease).UnixMilli(), workspace, now.UnixMilli(), limit).Scan(&id)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	if err != nil {
		return 0, err
	}
	servedAt := now.UnixNano()
	if _, err := tx.ExecContext(ctx, `
		UPDATE ci_workspace_dispatch SET last_pipeline_dispatch =
			CASE WHEN last_pipeline_dispatch >= ? THEN last_pipeline_dispatch + 1 ELSE ? END
		WHERE workspace_id = ?`, servedAt, servedAt, workspace); err != nil {
		return 0, err
	}
	return id, tx.Commit()
}

func (s *Store) RenewPipelineDispatch(ctx context.Context, id int64, token string, now time.Time, lease time.Duration) (bool, error) {
	res, err := s.db.ExecContext(ctx, `
		UPDATE pipelines SET dispatch_until = ?
		WHERE id = ? AND dispatch_token = ? AND dispatch_until > ? AND `+dispatchablePipeline,
		now.Add(lease).UnixMilli(), id, token, now.UnixMilli())
	if err != nil {
		return false, err
	}
	n, err := res.RowsAffected()
	return n == 1, err
}

func (s *Store) ReleasePipelineDispatch(ctx context.Context, id int64, token string, retry bool) error {
	_, err := s.db.ExecContext(ctx, `
		UPDATE pipelines SET dispatch_ready = CASE WHEN ? = 1 AND `+dispatchablePipeline+` THEN 1 ELSE dispatch_ready END,
			dispatch_token = '', dispatch_until = 0
		WHERE id = ? AND dispatch_token = ?`, boolToInt(retry), id, token)
	return err
}

func (s *Store) PipelineDispatchDepth(ctx context.Context) (int, error) {
	var n int
	err := s.readDB().QueryRowContext(ctx, `
		SELECT COUNT(*) FROM pipelines WHERE `+dispatchablePipeline+`
		AND ((dispatch_until = 0 AND dispatch_ready = 1)
		     OR (dispatch_until > 0 AND dispatch_until <= ?))`, time.Now().UnixMilli()).Scan(&n)
	return n, err
}

// Interrupted local commands may have performed side effects. Preserve their
// failure rather than rerunning them silently. Pending and remote jobs remain
// eligible to run or be picked up by the runner's separate lease.
func (s *Store) FailInterruptedPipelineJobs(ctx context.Context, id int64) error {
	match, args := jobDispatchPredicate(ctx, "jobs")
	_, err := s.db.ExecContext(ctx, `
		UPDATE jobs SET status = 'failure', exit_code = 1, finished_at = ?
		WHERE pipeline_id = ? AND status = 'running' AND runner_id IS NULL`+match,
		append([]any{nowUTC(), id}, args...)...)
	return err
}

// CancelPipeline records a terminal result even when there is no owner, and
// revokes the lease so in-flight commands cannot overwrite the cancellation.
func (s *Store) CancelPipeline(ctx context.Context, id int64) error {
	return s.abortPipeline(ctx, id, "canceled")
}

func (s *Store) FailPipelineDispatch(ctx context.Context, id int64) error {
	return s.abortPipeline(ctx, id, "failure")
}

func (s *Store) abortPipeline(ctx context.Context, id int64, status string) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	match, leaseArgs := pipelineDispatchPredicate(ctx)
	res, err := tx.ExecContext(ctx, `
		UPDATE pipelines SET status = ?, finished_at = ?,
			dispatch_ready = 0, dispatch_token = '', dispatch_until = 0
		WHERE id = ? AND `+dispatchablePipeline+match, append([]any{status, nowUTC(), id}, leaseArgs...)...)
	if err != nil {
		return err
	}
	if n, err := res.RowsAffected(); err != nil {
		return err
	} else if n == 0 {
		return nil
	}
	if _, err := tx.ExecContext(ctx, `
		UPDATE jobs SET status = 'canceled', finished_at = ?
		WHERE pipeline_id = ? AND status NOT IN ('success', 'failure', 'canceled')`, nowUTC(), id); err != nil {
		return err
	}
	return tx.Commit()
}

type pipelineDispatchKey struct{}

func WithPipelineDispatch(ctx context.Context, token string) context.Context {
	return context.WithValue(ctx, pipelineDispatchKey{}, token)
}

func pipelineDispatchPredicate(ctx context.Context) (string, []any) {
	token, _ := ctx.Value(pipelineDispatchKey{}).(string)
	if token == "" {
		return "", nil
	}
	return " AND dispatch_token = ? AND dispatch_until > ? AND " + dispatchablePipeline,
		[]any{token, time.Now().UnixMilli()}
}

func jobDispatchPredicate(ctx context.Context, jobTable string) (string, []any) {
	match, args := pipelineDispatchPredicate(ctx)
	if match == "" {
		return "", nil
	}
	return " AND " + jobTable + ".status NOT IN ('success', 'failure', 'canceled')" +
		" AND EXISTS (SELECT 1 FROM pipelines WHERE id = " + jobTable + ".pipeline_id" + match + ")", args
}

func checkDispatchWrite(result sql.Result, err error, predicate string) error {
	if err != nil || predicate == "" {
		return err
	}
	count, err := result.RowsAffected()
	if err == nil && count == 0 {
		return ErrNotFound
	}
	return err
}
