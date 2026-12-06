package store

import (
	"context"
	"database/sql"
	"errors"
	"time"
)

type Pipeline struct {
	ID          int64
	RepoID      int64
	CommitSHA   string
	Ref         string
	Workflow    string
	Status      string // pending | running | success | failure | canceled
	Trigger     string
	CreatedAt   time.Time
	StartedAt   *time.Time
	FinishedAt  *time.Time
	WorkflowSHA string

	// MergeQueueEntryID is used only when creating a queue validation run.
	MergeQueueEntryID int64
}

type Job struct {
	ID              int64
	PipelineID      int64
	Name            string
	Image           string
	Status          string
	ExitCode        int
	Needs           string // comma-separated job names
	MatrixKey       string // empty for non-matrix jobs
	ManualTriggered bool
	StartedAt       *time.Time
	FinishedAt      *time.Time
}

type JobLog struct {
	JobID     int64
	Seq       int64
	Timestamp time.Time
	Stream    string
	Line      string
}

func (s *Store) CreatePipeline(ctx context.Context, repoID int64, commitSHA, ref, workflow, trigger string) (*Pipeline, error) {
	if workflow == "" {
		workflow = "workflow.yaml"
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback() }()
	if err := s.lockRepository(ctx, tx, repoID); err != nil {
		return nil, err
	}
	if err := ensureWorkspaceForRepo(ctx, tx, repoID); err != nil {
		return nil, err
	}
	now := nowUTC()
	id, err := insertID(ctx, tx,
		`INSERT INTO pipelines (repo_id, commit_sha, ref, workflow, status, trigger, created_at)
		 VALUES (?, ?, ?, ?, 'pending', ?, ?)`,
		repoID, commitSHA, ref, workflow, trigger, now)
	if err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return s.GetPipeline(ctx, id)
}

func (s *Store) GetPipeline(ctx context.Context, id int64) (*Pipeline, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, repo_id, commit_sha, ref, workflow, status, trigger, created_at, started_at, finished_at, workflow_sha
		 FROM pipelines WHERE id = ?`, id)
	return scanPipeline(row)
}

// ListPipelinesForCommit returns every pipeline run against the given
// (repoID, commitSHA) tuple, newest first. Used by the auto-merge hook to
// check "is CI green on the head of the PR's source branch right now?".
func (s *Store) ListPipelinesForCommit(ctx context.Context, repoID int64, commitSHA string) ([]*Pipeline, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, repo_id, commit_sha, ref, workflow, status, trigger, created_at, started_at, finished_at, workflow_sha
		 FROM pipelines WHERE repo_id = ? AND commit_sha = ? ORDER BY created_at DESC LIMIT 20`,
		repoID, commitSHA)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Pipeline{}
	for rows.Next() {
		p, err := scanPipeline(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, p)
	}
	return out, rows.Err()
}

func (s *Store) ListPipelines(ctx context.Context, repoID int64, limit int) ([]*Pipeline, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, repo_id, commit_sha, ref, workflow, status, trigger, created_at, started_at, finished_at, workflow_sha
		 FROM pipelines WHERE repo_id = ? ORDER BY created_at DESC LIMIT ?`, repoID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Pipeline{}
	for rows.Next() {
		p, err := scanPipeline(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, p)
	}
	return out, rows.Err()
}

func (s *Store) UpdatePipelineStatus(ctx context.Context, id int64, status string) error {
	match, leaseArgs := pipelineDispatchPredicate(ctx)
	query := `UPDATE pipelines SET status = ?`
	args := []any{status}
	switch status {
	case "running":
		query += `, started_at = COALESCE(started_at, ?)`
		args = append(args, nowUTC())
	case "success", "failure", "canceled":
		query += `, finished_at = ?`
		args = append(args, nowUTC())
	}
	result, err := s.db.ExecContext(ctx, query+` WHERE id = ?`+match, append(append(args, id), leaseArgs...)...)
	return checkDispatchWrite(result, err, match)
}

func (s *Store) CreateJob(ctx context.Context, pipelineID int64, name, image string) (int64, error) {
	return s.CreateJobFull(ctx, pipelineID, name, image, "", "", "")
}

// CreateJobFull persists a new pipeline job. labelsCSV is the comma-joined
// `runs-on:` label list from the workflow — empty for hosted jobs, populated
// for self-hosted ones so the runner /claim query can match against the
// runner's own label set without re-parsing the workflow.
func (s *Store) CreateJobFull(ctx context.Context, pipelineID int64, name, image, needs, matrixKey, labelsCSV string) (int64, error) {
	id, err := insertID(ctx, s.db,
		`INSERT INTO jobs (pipeline_id, name, image, status, needs, matrix_key, labels)
		 VALUES (?, ?, ?, 'pending', ?, ?, ?)`,
		pipelineID, name, image, needs, matrixKey, labelsCSV)
	if err != nil {
		return 0, err
	}
	return id, nil
}

// SetJobStatus updates only the status column, without touching started_at /
// finished_at / exit_code. Used for transitions like 'pending' → 'manual_pending'
// → 'pending' that don't represent execution boundaries.
func (s *Store) SetJobStatus(ctx context.Context, id int64, status string) error {
	match, leaseArgs := jobDispatchPredicate(ctx, "jobs")
	res, err := s.db.ExecContext(ctx, `UPDATE jobs SET status = ? WHERE id = ?`+match, append([]any{status, id}, leaseArgs...)...)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// TriggerManualJob flips a job out of 'manual_pending' back to 'pending' so
// the next pipeline scheduler pass picks it up. Returns ErrNotFound if the
// job isn't currently in manual_pending state — defends against double-clicks
// + against an admin trying to "trigger" a job that's actually running.
func (s *Store) TriggerManualJob(ctx context.Context, jobID int64) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	if s.isPostgres() {
		var lockedID int64
		err := tx.QueryRowContext(ctx, `
			SELECT p.id FROM pipelines p JOIN jobs j ON j.pipeline_id = p.id
			WHERE j.id = ? AND j.status = 'manual_pending' FOR NO KEY UPDATE OF p`, jobID).Scan(&lockedID)
		if errors.Is(err, sql.ErrNoRows) {
			return ErrNotFound
		}
		if err != nil {
			return err
		}
	}
	var pipelineID int64
	err = tx.QueryRowContext(ctx, `
		UPDATE jobs SET status = 'pending', manual_triggered = 1
		WHERE id = ? AND status = 'manual_pending'
		RETURNING pipeline_id`, jobID).Scan(&pipelineID)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrNotFound
	}
	if err != nil {
		return err
	}
	if err := markPipelineDispatch(ctx, tx, pipelineID); err != nil {
		return err
	}
	return tx.Commit()
}

func (s *Store) UpdateJobStatus(ctx context.Context, id int64, status string, exitCode int) error {
	match, leaseArgs := jobDispatchPredicate(ctx, "jobs")
	query := `UPDATE jobs SET status = ?`
	args := []any{status}
	switch status {
	case "running":
		query += `, started_at = ?`
		args = append(args, nowUTC())
	case "success", "failure", "canceled":
		query += `, exit_code = ?, finished_at = ?`
		args = append(args, exitCode, nowUTC())
	}
	result, err := s.db.ExecContext(ctx, query+` WHERE id = ?`+match, append(append(args, id), leaseArgs...)...)
	return checkDispatchWrite(result, err, match)
}

func (s *Store) ListJobs(ctx context.Context, pipelineID int64) ([]*Job, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, pipeline_id, name, image, status, exit_code, needs, matrix_key, manual_triggered, started_at, finished_at
		 FROM jobs WHERE pipeline_id = ? ORDER BY id`, pipelineID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Job{}
	for rows.Next() {
		j, err := scanJob(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, j)
	}
	return out, rows.Err()
}

func (s *Store) GetJob(ctx context.Context, id int64) (*Job, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, pipeline_id, name, image, status, exit_code, needs, matrix_key, manual_triggered, started_at, finished_at
		 FROM jobs WHERE id = ?`, id)
	return scanJob(row)
}

func (s *Store) AppendJobLog(ctx context.Context, jobID int64, seq int64, stream, line string) error {
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO job_logs (job_id, seq, timestamp, stream, line) VALUES (?, ?, ?, ?, ?)`,
		jobID, seq, nowUTC(), stream, line)
	return err
}

// AppendJobLogAutoSeq appends a log line for jobID without the caller knowing
// the next sequence number. Used by the runner protocol (handleRunnerJobLog)
// where the runner can't know what's already been written by other callers
// or by retries.
//
// We compute the next seq atomically inside a transaction so concurrent calls
// for the same job never collide on the (job_id, seq) primary key.
func (s *Store) AppendJobLogAutoSeq(ctx context.Context, jobID int64, stream, line string) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer func() { _ = tx.Rollback() }()
	if s.isPostgres() {
		// SQLite serializes this tx behind its single writer connection.
		// Postgres runs transactions concurrently, so take the parent job's
		// row lock first; otherwise two appenders read the same MAX(seq).
		var locked int64
		if err := tx.QueryRowContext(ctx,
			`SELECT id FROM jobs WHERE id = ? FOR UPDATE`, jobID).Scan(&locked); err != nil {
			return err
		}
	}
	var next int64
	if err := tx.QueryRowContext(ctx,
		`SELECT COALESCE(MAX(seq) + 1, 0) FROM job_logs WHERE job_id = ?`, jobID,
	).Scan(&next); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx,
		`INSERT INTO job_logs (job_id, seq, timestamp, stream, line) VALUES (?, ?, ?, ?, ?)`,
		jobID, next, nowUTC(), stream, line,
	); err != nil {
		return err
	}
	return tx.Commit()
}

func (s *Store) ListJobLogs(ctx context.Context, jobID int64, fromSeq int64) ([]*JobLog, error) {
	return s.listJobLogs(ctx, jobID, fromSeq, 0)
}

func (s *Store) ListJobLogBatch(ctx context.Context, jobID, fromSeq int64, limit int) ([]*JobLog, error) {
	return s.listJobLogs(ctx, jobID, fromSeq, limit)
}

func (s *Store) listJobLogs(ctx context.Context, jobID, fromSeq int64, limit int) ([]*JobLog, error) {
	query := `SELECT job_id, seq, timestamp, stream, line FROM job_logs
		WHERE job_id = ? AND seq >= ? ORDER BY seq ASC`
	args := []any{jobID, fromSeq}
	if limit > 0 {
		query += " LIMIT ?"
		args = append(args, limit)
	}
	rows, err := s.db.QueryContext(ctx, query, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*JobLog{}
	for rows.Next() {
		var l JobLog
		var ts string
		if err := rows.Scan(&l.JobID, &l.Seq, &ts, &l.Stream, &l.Line); err != nil {
			return nil, err
		}
		l.Timestamp = parseTime(ts)
		out = append(out, &l)
	}
	return out, rows.Err()
}

func scanPipeline(rs rowScanner) (*Pipeline, error) {
	var p Pipeline
	var created string
	var started, finished sql.NullString
	if err := rs.Scan(&p.ID, &p.RepoID, &p.CommitSHA, &p.Ref, &p.Workflow, &p.Status,
		&p.Trigger, &created, &started, &finished, &p.WorkflowSHA); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	p.CreatedAt = parseTime(created)
	if started.Valid {
		t := parseTime(started.String)
		p.StartedAt = &t
	}
	if finished.Valid {
		t := parseTime(finished.String)
		p.FinishedAt = &t
	}
	return &p, nil
}

func scanJob(rs rowScanner) (*Job, error) {
	var j Job
	var manualTriggered int
	var started, finished sql.NullString
	if err := rs.Scan(&j.ID, &j.PipelineID, &j.Name, &j.Image, &j.Status, &j.ExitCode, &j.Needs, &j.MatrixKey, &manualTriggered, &started, &finished); err != nil {
		return nil, err
	}
	j.ManualTriggered = manualTriggered != 0
	if started.Valid {
		t := parseTime(started.String)
		j.StartedAt = &t
	}
	if finished.Valid {
		t := parseTime(finished.String)
		j.FinishedAt = &t
	}
	return &j, nil
}

// AddArtifact registers an uploaded artifact for a job.
func (s *Store) AddArtifact(ctx context.Context, pipelineID, jobID int64, name, storagePath string, size int64) (int64, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	var repoID int64
	if err := tx.QueryRowContext(ctx, `SELECT p.repo_id FROM pipelines p JOIN jobs j ON j.pipeline_id = p.id
		WHERE p.id = ? AND j.id = ?`, pipelineID, jobID).Scan(&repoID); err != nil {
		return 0, err
	}
	storage, err := s.lockRepositoryStorage(ctx, tx, repoID)
	if err != nil {
		return 0, err
	}
	if err := consumeStorage(ctx, tx, storage, repoID, size); err != nil {
		return 0, err
	}
	id, err := insertID(ctx, tx,
		`INSERT INTO ci_artifacts (pipeline_id, job_id, name, size_bytes, storage_path, created_at)
		 VALUES (?, ?, ?, ?, ?, ?)`,
		pipelineID, jobID, name, size, storagePath, nowUTC())
	if err != nil {
		return 0, err
	}
	return id, tx.Commit()
}

type Artifact struct {
	ID          int64
	PipelineID  int64
	JobID       int64
	Name        string
	SizeBytes   int64
	StoragePath string
	CreatedAt   time.Time
}

func (s *Store) ListArtifacts(ctx context.Context, pipelineID int64) ([]*Artifact, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, pipeline_id, job_id, name, size_bytes, storage_path, created_at
		 FROM ci_artifacts WHERE pipeline_id = ? ORDER BY name`, pipelineID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Artifact{}
	for rows.Next() {
		var a Artifact
		var created string
		if err := rows.Scan(&a.ID, &a.PipelineID, &a.JobID, &a.Name, &a.SizeBytes, &a.StoragePath, &created); err != nil {
			return nil, err
		}
		a.CreatedAt = parseTime(created)
		out = append(out, &a)
	}
	return out, rows.Err()
}

func (s *Store) GetArtifact(ctx context.Context, id int64) (*Artifact, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, pipeline_id, job_id, name, size_bytes, storage_path, created_at
		 FROM ci_artifacts WHERE id = ?`, id)
	return scanArtifact(row)
}

func (s *Store) GetPipelineArtifactByName(ctx context.Context, pipelineID int64, name string) (*Artifact, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, pipeline_id, job_id, name, size_bytes, storage_path, created_at
		 FROM ci_artifacts WHERE pipeline_id = ? AND name = ? ORDER BY id DESC LIMIT 1`,
		pipelineID, name)
	return scanArtifact(row)
}

func scanArtifact(row rowScanner) (*Artifact, error) {
	var a Artifact
	var created string
	if err := row.Scan(&a.ID, &a.PipelineID, &a.JobID, &a.Name, &a.SizeBytes, &a.StoragePath, &created); err != nil {
		return nil, err
	}
	a.CreatedAt = parseTime(created)
	return &a, nil
}

// CountByStatus returns counts of jobs in each status for a pipeline.
func (s *Store) CountJobsByStatus(ctx context.Context, pipelineID int64) (map[string]int, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT status, COUNT(*) FROM jobs WHERE pipeline_id = ? GROUP BY status`, pipelineID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]int{}
	for rows.Next() {
		var s string
		var n int
		if err := rows.Scan(&s, &n); err != nil {
			return nil, err
		}
		out[s] = n
	}
	return out, rows.Err()
}
