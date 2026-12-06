package store

import (
	"context"
	"database/sql"
	"errors"
	"time"
)

type MergeQueueSetting struct {
	Branch            string `json:"branch"`
	Workflow          string `json:"workflow"`
	DependencyScanJob string `json:"dependency_scan_job,omitempty"`
	SASTScanJob       string `json:"sast_scan_job,omitempty"`
}

type MergeQueueEntry struct {
	ID           int64  `json:"id"`
	RepoID       int64  `json:"-"`
	PRID         int64  `json:"-"`
	PRNumber     int    `json:"pr_number"`
	QueuedBy     int64  `json:"-"`
	TargetBranch string `json:"target_branch"`
	HeadSHA      string `json:"head_sha"`
	BaseSHA      string `json:"base_sha,omitempty"`
	CandidateSHA string `json:"candidate_sha,omitempty"`
	Workflow     string `json:"workflow,omitempty"`
	PipelineID   int64  `json:"pipeline_id,omitempty"`
	Status       string `json:"status"`
	Reason       string `json:"reason,omitempty"`
	CreatedAt    string `json:"created_at"`
	StartedAt    string `json:"-"`
	Cleanup      bool   `json:"-"`
}

const activeMergeQueueEntry = "status IN ('queued','checking')"
const mergeQueueColumns = `q.id, q.repo_id, q.pr_id, p.number, COALESCE(q.queued_by,0), q.target_branch, q.head_sha,
	q.base_sha, q.candidate_sha, q.workflow, COALESCE(q.pipeline_id,0), q.status, q.reason, q.created_at, q.started_at, q.cleanup_pending`
const mergeQueueFrom = " FROM merge_queue_entries q JOIN pull_requests p ON p.id = q.pr_id "

func (s *Store) MergeQueueWorkflow(ctx context.Context, repoID int64, branch string) (string, error) {
	var workflow string
	err := s.db.QueryRowContext(ctx, "SELECT workflow FROM merge_queue_settings WHERE repo_id = ? AND branch = ?", repoID, branch).Scan(&workflow)
	if errors.Is(err, sql.ErrNoRows) {
		return "", nil
	}
	return workflow, err
}

func (s *Store) GetMergeQueueSetting(ctx context.Context, repoID int64, branch string) (MergeQueueSetting, error) {
	setting := MergeQueueSetting{Branch: branch}
	err := s.db.QueryRowContext(ctx, `SELECT workflow, dependency_scan_job, sast_scan_job FROM merge_queue_settings
		WHERE repo_id = ? AND branch = ?`, repoID, branch).Scan(&setting.Workflow, &setting.DependencyScanJob, &setting.SASTScanJob)
	if errors.Is(err, sql.ErrNoRows) {
		return setting, nil
	}
	return setting, err
}

func (s *Store) ListMergeQueueSettings(ctx context.Context, repoID int64) ([]MergeQueueSetting, error) {
	rows, err := s.db.QueryContext(ctx, "SELECT branch, workflow, dependency_scan_job, sast_scan_job FROM merge_queue_settings WHERE repo_id = ? ORDER BY branch", repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []MergeQueueSetting{}
	for rows.Next() {
		var entry MergeQueueSetting
		if err := rows.Scan(&entry.Branch, &entry.Workflow, &entry.DependencyScanJob, &entry.SASTScanJob); err != nil {
			return nil, err
		}
		out = append(out, entry)
	}
	return out, rows.Err()
}

func (s *Store) SetMergeQueue(ctx context.Context, repoID int64, setting MergeQueueSetting) error {
	if setting.Workflow == "" {
		_, err := s.db.ExecContext(ctx, "DELETE FROM merge_queue_settings WHERE repo_id = ? AND branch = ?", repoID, setting.Branch)
		return err
	}
	_, err := s.db.ExecContext(ctx, `INSERT INTO merge_queue_settings(repo_id, branch, workflow, dependency_scan_job, sast_scan_job) VALUES (?, ?, ?, ?, ?)
		ON CONFLICT(repo_id, branch) DO UPDATE SET workflow = excluded.workflow,
		dependency_scan_job = excluded.dependency_scan_job, sast_scan_job = excluded.sast_scan_job`,
		repoID, setting.Branch, setting.Workflow, setting.DependencyScanJob, setting.SASTScanJob)
	return err
}

func (s *Store) EnqueueMerge(ctx context.Context, pr *PullRequest, userID int64, head string) (*MergeQueueEntry, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback()
	_, err = tx.ExecContext(ctx, `INSERT INTO merge_queue_entries(repo_id, pr_id, queued_by, target_branch, head_sha, created_at)
		VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(pr_id) WHERE `+activeMergeQueueEntry+` DO NOTHING`,
		pr.RepoID, pr.ID, userID, pr.TargetBranch, head, nowUTC())
	if err != nil {
		return nil, err
	}
	if _, err := tx.ExecContext(ctx, disableAutoMergeSQL+" AND auto_merge_enabled = 1", pr.ID); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return s.LatestMergeQueueEntry(ctx, pr.ID)
}

func (s *Store) LatestMergeQueueEntry(ctx context.Context, prID int64) (*MergeQueueEntry, error) {
	return scanMergeQueue(s.db.QueryRowContext(ctx, "SELECT "+mergeQueueColumns+mergeQueueFrom+" WHERE q.pr_id = ? ORDER BY q.id DESC LIMIT 1", prID))
}

func (s *Store) GetMergeQueueEntry(ctx context.Context, id int64) (*MergeQueueEntry, error) {
	return scanMergeQueue(s.db.QueryRowContext(ctx, "SELECT "+mergeQueueColumns+mergeQueueFrom+" WHERE q.id = ?", id))
}

func (s *Store) ListMergeQueue(ctx context.Context, repoID int64, branch string) ([]*MergeQueueEntry, error) {
	return s.queryMergeQueue(ctx, "WHERE q.repo_id = ? AND q.target_branch = ? ORDER BY CASE WHEN q."+activeMergeQueueEntry+
		" THEN 0 ELSE 1 END, CASE WHEN q."+activeMergeQueueEntry+" THEN q.id ELSE -q.id END LIMIT 100", repoID, branch)
}

func (s *Store) MergeQueueWork(ctx context.Context) ([]*MergeQueueEntry, error) {
	// Only the first active entry of each target branch may be checked.
	return s.queryMergeQueue(ctx, `WHERE q.cleanup_pending = 1 OR (q.`+activeMergeQueueEntry+` AND NOT EXISTS (
		SELECT 1 FROM merge_queue_entries earlier WHERE earlier.repo_id = q.repo_id AND earlier.target_branch = q.target_branch
		AND earlier.id < q.id AND earlier.`+activeMergeQueueEntry+`)) ORDER BY q.checked_at, q.id LIMIT 64`)
}

func (s *Store) queryMergeQueue(ctx context.Context, filter string, args ...any) ([]*MergeQueueEntry, error) {
	rows, err := s.db.QueryContext(ctx, "SELECT "+mergeQueueColumns+mergeQueueFrom+filter, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*MergeQueueEntry{}
	for rows.Next() {
		entry, err := scanMergeQueue(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, entry)
	}
	return out, rows.Err()
}

func scanMergeQueue(rs rowScanner) (*MergeQueueEntry, error) {
	var q MergeQueueEntry
	var cleanup int
	err := rs.Scan(&q.ID, &q.RepoID, &q.PRID, &q.PRNumber, &q.QueuedBy, &q.TargetBranch, &q.HeadSHA,
		&q.BaseSHA, &q.CandidateSHA, &q.Workflow, &q.PipelineID, &q.Status, &q.Reason, &q.CreatedAt, &q.StartedAt, &cleanup)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	q.Cleanup = cleanup != 0
	return &q, err
}

func (s *Store) MarkMergeQueueChecked(ctx context.Context, id int64, at time.Time) error {
	_, err := s.db.ExecContext(ctx, "UPDATE merge_queue_entries SET checked_at = ? WHERE id = ?", fixedUTC(at), id)
	return err
}

func (s *Store) SetMergeQueueCandidate(ctx context.Context, id int64, base, candidate, workflow string) error {
	_, err := s.db.ExecContext(ctx, `UPDATE merge_queue_entries SET base_sha = ?, candidate_sha = ?, workflow = ?,
		status = 'checking', started_at = ?, pipeline_id = NULL WHERE id = ? AND `+activeMergeQueueEntry,
		base, candidate, workflow, nowUTC(), id)
	return err
}

func (s *Store) FinishMergeQueueEntry(ctx context.Context, id int64, status, reason string) error {
	_, err := s.db.ExecContext(ctx, `UPDATE merge_queue_entries SET status = ?, reason = ?, cleanup_pending = 1
		WHERE id = ? AND `+activeMergeQueueEntry, status, reason, id)
	return err
}

func (s *Store) ClearMergeQueueCleanup(ctx context.Context, id int64) error {
	_, err := s.db.ExecContext(ctx, "UPDATE merge_queue_entries SET cleanup_pending = 0 WHERE id = ?", id)
	return err
}
