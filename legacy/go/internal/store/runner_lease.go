package store

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"time"
)

const RunnerJobLease = time.Minute

const runnerLeasePredicate = `jobs.id = ? AND jobs.runner_id = ? AND jobs.runner_token_hash = ?
	AND jobs.runner_lease_until > ? AND EXISTS (
		SELECT 1 FROM pipelines p JOIN repos r ON r.id = p.repo_id
		JOIN runners rr ON rr.id = jobs.runner_id AND ` + runnerJobScope + `
		WHERE p.id = jobs.pipeline_id
		AND (jobs.status <> 'running' OR p.` + dispatchablePipeline + `)
	)`

func runnerLeaseParams(runnerID, jobID int64, token string) []any {
	return []any{jobID, runnerID, runnerJobTokenHash(token), time.Now().UnixMilli()}
}

func runnerJobTokenHash(token string) string {
	sum := sha256.Sum256([]byte(token))
	return hex.EncodeToString(sum[:])
}

// CheckRunnerLease checks scope and expiry against the persistent claim.
func (s *Store) CheckRunnerLease(ctx context.Context, runnerID, jobID int64, token string) (string, error) {
	var state string
	err := s.db.QueryRowContext(ctx, `SELECT status FROM jobs WHERE `+runnerLeasePredicate,
		runnerLeaseParams(runnerID, jobID, token)...).Scan(&state)
	if errors.Is(err, sql.ErrNoRows) {
		return "", ErrNotFound
	}
	return state, err
}

func (s *Store) RenewRunnerLease(ctx context.Context, runnerID, jobID int64, token string) error {
	params := append([]any{time.Now().Add(RunnerJobLease).UnixMilli()}, runnerLeaseParams(runnerID, jobID, token)...)
	res, err := s.db.ExecContext(ctx,
		`UPDATE jobs SET runner_lease_until = ? WHERE status = 'running' AND `+runnerLeasePredicate, params...)
	if err != nil {
		return err
	}
	n, err := res.RowsAffected()
	if err == nil && n == 0 {
		return ErrNotFound
	}
	return err
}

// ActiveRunnerJobForToken is used by the job artifact endpoints. Control
// callbacks also require the runner credential in addition to the job token.
func (s *Store) ActiveRunnerJobForToken(ctx context.Context, token string) (int64, error) {
	return s.runnerJobForToken(ctx, token, "running")
}

// SuccessfulRunnerJobForToken authorizes cache publication after a runner's
// successful result is durable, during the terminal lease window.
func (s *Store) SuccessfulRunnerJobForToken(ctx context.Context, token string) (int64, error) {
	return s.runnerJobForToken(ctx, token, "success")
}

func (s *Store) runnerJobForToken(ctx context.Context, token, status string) (int64, error) {
	var id int64
	err := s.db.QueryRowContext(ctx, `
		SELECT j.id FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
		JOIN repos r ON r.id = p.repo_id
		JOIN runners rr ON rr.id = j.runner_id AND `+runnerJobScope+`
		WHERE j.runner_token_hash = ? AND j.runner_lease_until > ? AND j.status = ?
		AND (j.status = 'success' OR p.`+dispatchablePipeline+`)`,
		runnerJobTokenHash(token), time.Now().UnixMilli(), status).Scan(&id)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, ErrNotFound
	}
	return id, err
}

func (s *Store) AppendRunnerJobLogs(ctx context.Context, runnerID, jobID int64, token string, logs []JobLog) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	// Lock the claimed job row while allocating log sequence numbers.
	result, err := tx.ExecContext(ctx, `UPDATE jobs SET runner_lease_until = runner_lease_until
		WHERE status = 'running' AND `+runnerLeasePredicate, runnerLeaseParams(runnerID, jobID, token)...)
	if err != nil {
		return err
	}
	affected, err := result.RowsAffected()
	if err != nil {
		return err
	}
	if affected == 0 {
		return ErrNotFound
	}
	var seq int64
	if err := tx.QueryRowContext(ctx, `SELECT COALESCE(MAX(seq) + 1, 0) FROM job_logs WHERE job_id = ?`,
		jobID).Scan(&seq); err != nil {
		return err
	}
	for _, line := range logs {
		if _, err := tx.ExecContext(ctx, `INSERT INTO job_logs (job_id, seq, timestamp, stream, line)
			VALUES (?, ?, ?, ?, ?)`, jobID, seq, nowUTC(), line.Stream, line.Line); err != nil {
			return err
		}
		seq++
	}
	return tx.Commit()
}

// CompleteExternalJob records the result and schedules pipeline continuation
// in one transaction. A retried acknowledgement of the same result is safe.
func (s *Store) CompleteExternalJob(ctx context.Context, runnerID, jobID int64, token, state string, exitCode int) error {
	switch state {
	case "success", "failure", "canceled":
	default:
		return fmt.Errorf("invalid terminal status %q", state)
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	if s.isPostgres() {
		// Cancellation takes the pipeline lock before changing its jobs.
		var lockedID int64
		err := tx.QueryRowContext(ctx, `
			SELECT p.id FROM pipelines p JOIN jobs ON jobs.pipeline_id = p.id
			WHERE `+runnerLeasePredicate+` FOR NO KEY UPDATE OF p`,
			runnerLeaseParams(runnerID, jobID, token)...).Scan(&lockedID)
		if errors.Is(err, sql.ErrNoRows) {
			return ErrNotFound
		}
		if err != nil {
			return err
		}
	}
	params := runnerLeaseParams(runnerID, jobID, token)
	var pipelineID, deploymentID int64
	err = tx.QueryRowContext(ctx,
		`UPDATE jobs SET status = ?, exit_code = ?, finished_at = ?, runner_lease_until = ?
		WHERE status = 'running' AND `+runnerLeasePredicate+` RETURNING pipeline_id, COALESCE(runner_deployment_id, 0)`,
		append([]any{state, exitCode, nowUTC(), time.Now().Add(RunnerJobLease).UnixMilli()}, params...)...).Scan(&pipelineID, &deploymentID)
	if errors.Is(err, sql.ErrNoRows) {
		var oldState string
		var oldCode int
		err := tx.QueryRowContext(ctx, `SELECT status, exit_code FROM jobs WHERE `+runnerLeasePredicate,
			params...).Scan(&oldState, &oldCode)
		if err == nil && oldState == state && oldCode == exitCode {
			return nil
		}
		if err == nil || errors.Is(err, sql.ErrNoRows) {
			return ErrNotFound
		}
		return err
	}
	if err != nil {
		return err
	}
	if err := recordRunnerDeployment(ctx, tx, pipelineID, deploymentID, state); err != nil {
		return err
	}
	if err := markPipelineDispatch(ctx, tx, pipelineID); err != nil {
		return err
	}
	return tx.Commit()
}

// ExpireRunnerLeases fails interrupted jobs instead of replaying deploys or
// other steps after the runner's outcome becomes unknown. The user can retry
// the pipeline explicitly once they have checked downstream state.
func (s *Store) ExpireRunnerLeases(ctx context.Context, now time.Time) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	const expired = `status = 'running' AND (runner_id IS NOT NULL OR runner_token_hash <> '') AND runner_lease_until <= ?`
	query := `UPDATE jobs SET status = 'failure', exit_code = 1, finished_at = ?,
		runner_token_hash = '', runner_lease_until = 0 WHERE ` + expired
	args := []any{nowUTC(), now.UnixMilli()}
	if s.isPostgres() {
		// Hold the pipeline before changing its jobs. Busy pipelines are
		// visited by the next reaper pass.
		query = `WITH due_pipelines AS (
			SELECT p.id FROM pipelines p
			WHERE EXISTS (SELECT 1 FROM jobs WHERE pipeline_id = p.id AND ` + expired + `)
			ORDER BY p.id FOR NO KEY UPDATE OF p SKIP LOCKED
		) ` + query + ` AND pipeline_id IN (SELECT id FROM due_pipelines)`
		args = append([]any{now.UnixMilli()}, args...)
	}
	rows, err := tx.QueryContext(ctx, query+` RETURNING id, pipeline_id, COALESCE(runner_deployment_id, 0)`, args...)
	if err != nil {
		return err
	}
	defer rows.Close()
	type expiredJob struct{ id, pipelineID, deploymentID int64 }
	var jobs []expiredJob
	for rows.Next() {
		var job expiredJob
		if err := rows.Scan(&job.id, &job.pipelineID, &job.deploymentID); err != nil {
			_ = rows.Close()
			return err
		}
		jobs = append(jobs, job)
	}
	if err := rows.Err(); err != nil {
		_ = rows.Close()
		return err
	}
	if err := rows.Close(); err != nil {
		return err
	}
	for _, job := range jobs {
		if _, err := tx.ExecContext(ctx, `
			INSERT INTO job_logs(job_id, seq, timestamp, stream, line)
			VALUES (?, (SELECT COALESCE(MAX(seq)+1, 0) FROM job_logs WHERE job_id = ?), ?,
				'system', 'Runner lease expired. Check any external effects before retrying.')`,
			job.id, job.id, nowUTC()); err != nil {
			return err
		}
		if err := recordRunnerDeployment(ctx, tx, job.pipelineID, job.deploymentID, "failure"); err != nil {
			return err
		}
		if err := markPipelineDispatch(ctx, tx, job.pipelineID); err != nil {
			return err
		}
	}
	return tx.Commit()
}

func recordRunnerDeployment(ctx context.Context, tx *sql.Tx, pipelineID, deploymentID int64, state string) error {
	if deploymentID <= 0 {
		return nil
	}
	if state != "success" {
		state = "failed"
	}
	now := nowUTC()
	_, err := tx.ExecContext(ctx, `
		UPDATE deployments SET state = ?, updated_at = ?, finished_at = ?
		WHERE id = ? AND pipeline_id = ? AND state = 'in_progress'`, state, now, now, deploymentID, pipelineID)
	return err
}
