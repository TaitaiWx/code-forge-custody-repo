package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"errors"
	"strings"
	"time"
)

// RunnerQueueStats returns the database-wide external queue depth and the number
// of enabled runners with a recent heartbeat.
func (s *Store) RunnerQueueStats(ctx context.Context) (queued, online int, err error) {
	err = s.readDB().QueryRowContext(ctx, `SELECT
		(SELECT COUNT(*) FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
		 JOIN repos r ON r.id = p.repo_id
		 WHERE j.status = 'queued-external' AND r.deleted_at = '' AND p.`+dispatchablePipeline+`),
		(SELECT COUNT(*) FROM runners WHERE last_seen > ? AND COALESCE(disabled_reason, '') = '')`,
		fixedUTC(time.Now().Add(-RunnerHeartbeatGrace))).Scan(&queued, &online)
	return queued, online, err
}

// QueueJobForExternalRunner moves a pending or freshly approved job to
// 'queued-external'. The in-process worker skips this
// state; only POST /api/runners/claim picks it up. Returns ErrNotFound if no
// such job exists or if it has already been dispatched.
func (s *Store) QueueJobForExternalRunner(ctx context.Context, jobID int64, deploymentID ...int64) error {
	match, args := jobDispatchPredicate(ctx, "jobs")
	var delivery sql.NullInt64
	if len(deploymentID) != 0 && deploymentID[0] > 0 {
		delivery = sql.NullInt64{Int64: deploymentID[0], Valid: true}
	}
	res, err := s.db.ExecContext(ctx,
		`UPDATE jobs SET status = 'queued-external', runner_deployment_id = ?
		 WHERE id = ? AND status IN ('pending', 'awaiting_approval')
		 AND (CAST(? AS BIGINT) IS NULL OR EXISTS (
		     SELECT 1 FROM deployments d WHERE d.id = ? AND d.pipeline_id = jobs.pipeline_id
		     AND d.state IN ('in_progress', 'success')
		 ))`+match,
		append([]any{delivery, jobID, delivery, delivery}, args...)...)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// ClaimedJob is the structure handed to a runner that successfully claimed a
// job via POST /api/runners/claim. The runner uses these fields to clone the
// repo at the right commit and run the named job. The Token field is a
// short-lived secret used to authenticate /api/runners/jobs/{id}/log + status
// callbacks.
type ClaimedJob struct {
	JobID     int64
	Name      string // the YAML job key (e.g. "build")
	Image     string
	MatrixKey string // empty for non-matrix jobs
	Labels    []string

	RepoID    int64
	RepoOwner string
	RepoName  string
	Ref       string // e.g. "refs/heads/main"
	CommitSHA string
	Workflow  string
	Trigger   string

	PipelineID int64

	// JobToken is returned only at claim time. The database stores its hash.
	JobToken string
}

// runnerJobScope selects active repositories accessible to the stored runner
// scope. Instance runners have neither ID; org runners match the owning org.
// Malformed scopes with both IDs set have no access.
const runnerJobScope = `COALESCE(rr.disabled_reason, '') = ''
	AND r.deleted_at = ''
	AND (rr.repo_id IS NULL OR rr.org_id IS NULL)
	AND (rr.repo_id IS NULL OR rr.repo_id = r.id)
	AND (rr.org_id IS NULL OR rr.org_id = r.org_id)`

// ClaimNextJobForRunner claims a matching job from the least recently served
// workspace with capacity. It returns (nil, nil) when no job is available.
func (s *Store) ClaimNextJobForRunner(ctx context.Context, runnerID int64, pinnedWorkflowSupport ...bool) (*ClaimedJob, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback() }()
	now := time.Now()
	if !s.isPostgres() {
		if _, err := tx.ExecContext(ctx, `UPDATE runners SET last_seen = last_seen WHERE id = ?`, runnerID); err != nil {
			return nil, err
		}
	}

	var workspace string
	supportsPinnedWorkflow := len(pinnedWorkflowSupport) > 0 && pinnedWorkflowSupport[0]
	picked, err := func() (*ClaimedJob, error) {
		rows, err := tx.QueryContext(ctx,
			`WITH workspace_usage AS (
			   SELECT rw.workspace_id, COUNT(*) AS running
			   FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
			   JOIN repository_workspaces rw ON rw.repo_id = p.repo_id
			   WHERE j.status = 'running' AND j.runner_id IS NOT NULL
			   GROUP BY rw.workspace_id
			 )
			 SELECT j.id, j.name, j.image, j.matrix_key, j.labels, j.pipeline_id,
			        p.repo_id, p.ref, p.commit_sha, p.workflow, p.trigger,
			        COALESCE(o.name, u.username), r.name, rr.labels, rw.workspace_id
			 FROM jobs j
			 JOIN pipelines p ON p.id = j.pipeline_id
			 JOIN repos r ON r.id = p.repo_id
			 JOIN repository_workspaces rw ON rw.repo_id = r.id
			 JOIN ci_workspace_dispatch w ON w.workspace_id = rw.workspace_id
			 LEFT JOIN workspace_usage active ON active.workspace_id = w.workspace_id
			 JOIN users u ON u.id = r.owner_id
			 LEFT JOIN orgs o ON o.id = r.org_id
			 JOIN runners rr ON rr.id = ? AND `+runnerJobScope+`
			 WHERE j.status = 'queued-external' AND p.`+dispatchablePipeline+` AND COALESCE(active.running, 0) < w.runner_job_limit
			   AND (p.workflow_sha = '' OR ? = 1) AND length(p.commit_sha) <> 64 AND j.runner_service_level = 0
			 ORDER BY w.last_runner_dispatch, j.id`, runnerID, boolToInt(supportsPinnedWorkflow))
		if err != nil {
			return nil, err
		}
		defer rows.Close()
		var runnerLabels map[string]bool
		for rows.Next() {
			var job ClaimedJob
			var labelsCSV, runnerCSV, candidateWorkspace string
			if err := rows.Scan(
				&job.JobID, &job.Name, &job.Image, &job.MatrixKey, &labelsCSV,
				&job.PipelineID,
				&job.RepoID, &job.Ref, &job.CommitSHA, &job.Workflow, &job.Trigger,
				&job.RepoOwner, &job.RepoName, &runnerCSV, &candidateWorkspace,
			); err != nil {
				return nil, err
			}
			if runnerLabels == nil {
				runnerLabels = normSetLowerString(runnerCSV)
			}
			jobLabels := normSetLowerString(labelsCSV)
			if subsetOf(jobLabels, runnerLabels) {
				job.Labels = stringSetToSlice(jobLabels)
				workspace = candidateWorkspace
				return &job, nil
			}
		}
		return nil, rows.Err()
	}()
	if err != nil {
		return nil, err
	}
	if picked == nil {
		return nil, nil
	}
	lock := `SELECT runner_job_limit FROM ci_workspace_dispatch WHERE workspace_id = ?`
	if s.isPostgres() {
		lock += " FOR UPDATE SKIP LOCKED"
	}
	var limit int
	err = tx.QueryRowContext(ctx, lock, workspace).Scan(&limit)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}

	tokBytes := make([]byte, 32)
	if _, err := rand.Read(tokBytes); err != nil {
		return nil, err
	}
	picked.JobToken = "forged_job_" + hex.EncodeToString(tokBytes)
	// Recheck eligibility and count running jobs until completion or expiry is
	// recorded. A renewal near expiry cannot open a second slot concurrently.
	res, err := tx.ExecContext(ctx,
		`UPDATE jobs
		    SET status = 'running', runner_id = ?, claimed_at = ?, started_at = ?,
		        runner_token_hash = ?, runner_lease_until = ?
		  WHERE id = ? AND status = 'queued-external' AND runner_service_level = 0 AND EXISTS (
		      SELECT 1 FROM pipelines p JOIN repos r ON r.id = p.repo_id
		      JOIN repository_workspaces rw ON rw.repo_id = r.id
		      JOIN runners rr ON rr.id = ? AND `+runnerJobScope+`
		      WHERE p.id = jobs.pipeline_id AND rw.workspace_id = ? AND p.`+dispatchablePipeline+`
		        AND p.commit_sha = ? AND length(p.commit_sha) <> 64
		  ) AND (SELECT COUNT(*)
		      FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id
		      JOIN repository_workspaces rw ON rw.repo_id = p.repo_id
		      WHERE rw.workspace_id = ? AND j.status = 'running' AND j.runner_id IS NOT NULL) < ?`,
		runnerID, nowUTC(), nowUTC(), runnerJobTokenHash(picked.JobToken),
		now.Add(RunnerJobLease).UnixMilli(), picked.JobID, runnerID, workspace, picked.CommitSHA, workspace, limit)
	if err != nil {
		return nil, err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		// Race lost — the caller should retry.
		return nil, nil
	}
	servedAt := now.UnixNano()
	if _, err := tx.ExecContext(ctx, `
		UPDATE ci_workspace_dispatch SET last_runner_dispatch =
			CASE WHEN last_runner_dispatch >= ? THEN last_runner_dispatch + 1 ELSE ? END
		WHERE workspace_id = ?`, servedAt, servedAt, workspace); err != nil {
		return nil, err
	}

	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return picked, nil
}

// GetJobByID fetches a job row. Used by the runner log/status handlers to
// verify the job exists and the calling runner owns it.
func (s *Store) GetJobByID(ctx context.Context, jobID int64) (*Job, error) {
	row := s.readDB().QueryRowContext(ctx,
		`SELECT id, pipeline_id, name, image, status, exit_code, needs, matrix_key, runner_id
		 FROM jobs WHERE id = ?`, jobID)
	var j Job
	var needs, matrixKey string
	var runnerID sql.NullInt64
	err := row.Scan(&j.ID, &j.PipelineID, &j.Name, &j.Image, &j.Status, &j.ExitCode, &needs, &matrixKey, &runnerID)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	j.Needs = needs
	j.MatrixKey = matrixKey
	return &j, nil
}

// JobRunnerID returns the runner_id column for a job, or 0 if NULL. Used by
// the runner log/status handlers to verify ownership.
func (s *Store) JobRunnerID(ctx context.Context, jobID int64) (int64, error) {
	var rid sql.NullInt64
	err := s.readDB().QueryRowContext(ctx,
		`SELECT runner_id FROM jobs WHERE id = ?`, jobID).Scan(&rid)
	if errors.Is(err, sql.ErrNoRows) {
		return 0, ErrNotFound
	}
	if err != nil {
		return 0, err
	}
	if !rid.Valid {
		return 0, nil
	}
	return rid.Int64, nil
}

// --- helpers ----------------------------------------------------------------

func normSetLowerString(csv string) map[string]bool {
	out := map[string]bool{}
	for _, raw := range strings.Split(csv, ",") {
		s := strings.ToLower(strings.TrimSpace(raw))
		if s != "" {
			out[s] = true
		}
	}
	return out
}

func subsetOf(needs, haves map[string]bool) bool {
	for k := range needs {
		if !haves[k] {
			return false
		}
	}
	return true
}

func stringSetToSlice(m map[string]bool) []string {
	out := make([]string, 0, len(m))
	for k := range m {
		out = append(out, k)
	}
	return out
}
