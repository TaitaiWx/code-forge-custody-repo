package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"
)

// QueueJobForExternalRunner moves a job from 'pending' (the default state set
// by CreateJobFull) to 'queued-external'. The in-process worker skips this
// state; only POST /api/runners/claim picks it up. Returns ErrNotFound if no
// such job exists or if it's already moved past 'pending'.
func (s *Store) QueueJobForExternalRunner(ctx context.Context, jobID int64) error {
	res, err := s.db.ExecContext(ctx,
		`UPDATE jobs SET status = 'queued-external'
		 WHERE id = ? AND status = 'pending'`,
		jobID)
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

	PipelineID int64

	// JobToken is the one-shot bearer the runner uses for log/status push.
	// Stored in-memory in the engine's jobTokens map alongside the existing
	// artifact-upload token mechanism, but for the runner protocol we hand it
	// out here. NOT persisted — if forged restarts, the runner is expected to
	// drop its current job and call /claim again.
	JobToken string
}

// ClaimNextJobForRunner atomically grabs the first 'queued-external' job whose
// label set is a subset of the runner's label set, sets its status to
// 'running' + runner_id + claimed_at + started_at, and returns the metadata
// the runner needs to execute it.
//
// Returns (nil, nil) when no claimable job exists — the runner should retry
// later (the heartbeat / poll loop is the canonical caller).
//
// Atomicity: we issue UPDATE ... RETURNING in one round-trip, so two runners
// racing for the same job result in exactly one winning the claim and the
// other receiving "no rows". SQLite supports RETURNING since 3.35 (2021); the
// modernc.org/sqlite driver passes it through.
func (s *Store) ClaimNextJobForRunner(ctx context.Context, runnerID int64, runnerLabels []string) (*ClaimedJob, error) {
	runnerSet := normSetLower(runnerLabels)

	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer func() { _ = tx.Rollback() }()

	// Step 1: pull every queued-external job ID + labels. We compare label
	// subset in Go because SQLite has no native set-contains operator over
	// comma-joined text columns; with the per-runner-job throughput we expect
	// (one claim per few seconds at most), the cost is negligible.
	type candidate struct {
		c         ClaimedJob
		labelsRaw string
	}
	picked, err := func() (*candidate, error) {
		rows, err := tx.QueryContext(ctx,
			`SELECT j.id, j.name, j.image, j.matrix_key, j.labels, j.pipeline_id,
			        p.repo_id, p.ref, p.commit_sha,
			        u.username, r.name
			 FROM jobs j
			 JOIN pipelines p ON p.id = j.pipeline_id
			 JOIN repos r ON r.id = p.repo_id
			 JOIN users u ON u.id = r.owner_id
			 WHERE j.status = 'queued-external'
			 ORDER BY j.id ASC`)
		if err != nil {
			return nil, err
		}
		defer rows.Close()
		for rows.Next() {
			var c candidate
			var labelsCSV string
			if err := rows.Scan(
				&c.c.JobID, &c.c.Name, &c.c.Image, &c.c.MatrixKey, &labelsCSV,
				&c.c.PipelineID,
				&c.c.RepoID, &c.c.Ref, &c.c.CommitSHA,
				&c.c.RepoOwner, &c.c.RepoName,
			); err != nil {
				return nil, err
			}
			c.labelsRaw = labelsCSV
			jobLabels := normSetLowerString(labelsCSV)
			if subsetOf(jobLabels, runnerSet) {
				c.c.Labels = stringSetToSlice(jobLabels)
				return &c, nil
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

	// Step 2: atomic claim — only succeed if the job is STILL queued-external.
	// Another runner could have claimed it between our SELECT and now.
	res, err := tx.ExecContext(ctx,
		`UPDATE jobs
		    SET status = 'running', runner_id = ?, claimed_at = ?, started_at = ?
		  WHERE id = ? AND status = 'queued-external'`,
		runnerID, nowUTC(), nowUTC(), picked.c.JobID)
	if err != nil {
		return nil, err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		// Race lost — the caller should retry.
		return nil, nil
	}

	// Issue a job token (32 random bytes) the runner uses to authenticate its
	// log / status callbacks. The CI engine already has a jobTokens map; we
	// don't write into it from the store package (that would create an import
	// cycle), so the handler stashes it after we return. Generate it here so
	// the store row + handler stay in sync.
	tokBytes := make([]byte, 32)
	if _, err := rand.Read(tokBytes); err != nil {
		return nil, fmt.Errorf("token entropy: %w", err)
	}
	picked.c.JobToken = "forged_job_" + hex.EncodeToString(tokBytes)

	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return &picked.c, nil
}

// CompleteExternalJob is called by the runner via POST
// /api/runners/jobs/{id}/status when the job finishes. status is
// "success" | "failure" | "canceled". Mirrors UpdateJobStatus's writes but is
// idempotent — calling it on an already-completed job is a no-op (returns
// ErrNotFound).
func (s *Store) CompleteExternalJob(ctx context.Context, jobID int64, status string, exitCode int) error {
	switch status {
	case "success", "failure", "canceled":
	default:
		return fmt.Errorf("invalid terminal status %q", status)
	}
	res, err := s.db.ExecContext(ctx,
		`UPDATE jobs
		    SET status = ?, exit_code = ?, finished_at = ?
		  WHERE id = ? AND status = 'running'`,
		status, exitCode, nowUTC(), jobID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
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

func normSetLower(in []string) map[string]bool {
	out := make(map[string]bool, len(in))
	for _, s := range in {
		s = strings.ToLower(strings.TrimSpace(s))
		if s != "" {
			out[s] = true
		}
	}
	return out
}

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
