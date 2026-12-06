package store

import (
	"context"
	"database/sql"
	"errors"
	"time"

	"github.com/fengwenxuan/forged/internal/secretscan"
)

type SecretHistoryScan struct {
	RepoID       int64  `json:"-"`
	ActorID      int64  `json:"-"`
	Generation   int64  `json:"generation"`
	Status       string `json:"status"`
	TotalObjects int64  `json:"total_objects"`
	Checked      int64  `json:"checked_objects"`
	Skipped      int64  `json:"skipped_objects"`
	FindingCount int64  `json:"finding_count"`
	Reason       string `json:"reason,omitempty"`
	RequestedAt  string `json:"requested_at"`
	SnapshotAt   string `json:"snapshot_at,omitempty"`
	FinishedAt   string `json:"finished_at,omitempty"`
	Cleanup      bool   `json:"-"`
}

func (scan SecretHistoryScan) Active() bool {
	return scan.Status == "queued" || scan.Status == "running"
}

const secretHistoryColumns = `repo_id, COALESCE(actor_id,0), generation, status, total_objects, checked_objects,
	skipped_objects, finding_count, reason, requested_at, snapshot_at, finished_at, cleanup_pending`

func readSecretHistory(row interface{ Scan(...any) error }) (SecretHistoryScan, error) {
	var scan SecretHistoryScan
	err := row.Scan(scan.fields()...)
	if errors.Is(err, sql.ErrNoRows) {
		err = ErrNotFound
	}
	return scan, err
}

func (scan *SecretHistoryScan) fields() []any {
	return []any{&scan.RepoID, &scan.ActorID, &scan.Generation, &scan.Status, &scan.TotalObjects, &scan.Checked,
		&scan.Skipped, &scan.FindingCount, &scan.Reason, &scan.RequestedAt, &scan.SnapshotAt, &scan.FinishedAt, &scan.Cleanup}
}

// QueueSecretHistory starts one scan per repository or returns the existing
// scan. Findings from the previous generation are removed in the same commit.
func (s *Store) QueueSecretHistory(ctx context.Context, repoID, actorID int64) (SecretHistoryScan, bool, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return SecretHistoryScan{}, false, err
	}
	defer tx.Rollback()
	now := nowUTC()
	scan, err := readSecretHistory(tx.QueryRowContext(ctx, `INSERT INTO secret_history_scans
		(repo_id, actor_id, status, requested_at, updated_at)
		VALUES (?, ?, 'queued', ?, ?) ON CONFLICT(repo_id) DO UPDATE SET
			generation = secret_history_scans.generation + 1, actor_id = excluded.actor_id, status = 'queued',
			requested_at = excluded.requested_at, updated_at = excluded.updated_at,
			total_objects = 0, checked_objects = 0, skipped_objects = 0, finding_count = 0,
			snapshot_at = '', finished_at = '', reason = ''
		WHERE secret_history_scans.status NOT IN ('queued','running') AND secret_history_scans.cleanup_pending = 0
		RETURNING `+secretHistoryColumns, repoID, actorID, now, now))
	if errors.Is(err, ErrNotFound) {
		existing, err := readSecretHistory(tx.QueryRowContext(ctx,
			"SELECT "+secretHistoryColumns+" FROM secret_history_scans WHERE repo_id = ?", repoID))
		return existing, false, err
	}
	if err != nil {
		return scan, false, err
	}
	if _, err := tx.ExecContext(ctx, "DELETE FROM secret_history_findings WHERE repo_id = ?", repoID); err != nil {
		return scan, false, err
	}
	return scan, true, tx.Commit()
}

func (s *Store) GetSecretHistory(ctx context.Context, repoID int64) (SecretHistoryScan, error) {
	return readSecretHistory(s.db.QueryRowContext(ctx,
		"SELECT "+secretHistoryColumns+" FROM secret_history_scans WHERE repo_id = ?", repoID))
}

func (s *Store) SecretHistoryWork(ctx context.Context) ([]int64, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT repo_id FROM secret_history_scans
		WHERE (status IN ('queued','running') OR cleanup_pending = 1) AND updated_at <= ?
		ORDER BY updated_at, repo_id LIMIT 32`, nowUTC())
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var ids []int64
	for rows.Next() {
		var id int64
		if err := rows.Scan(&id); err != nil {
			return nil, err
		}
		ids = append(ids, id)
	}
	return ids, rows.Err()
}

func (s *Store) DelaySecretHistory(ctx context.Context, repoID int64, duration time.Duration) error {
	now := time.Now()
	_, err := s.db.ExecContext(ctx, `UPDATE secret_history_scans SET updated_at = ?
		WHERE repo_id = ? AND (status IN ('queued','running') OR cleanup_pending = 1) AND updated_at <= ?`,
		fixedUTC(now.Add(duration)), repoID, fixedUTC(now))
	return err
}

func (s *Store) StartSecretHistory(ctx context.Context, scan SecretHistoryScan, snapshot secretscan.HistorySnapshot) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	active, err := s.lockActiveSecretHistoryRepository(ctx, tx, scan.RepoID)
	if err != nil || !active {
		return err
	}
	now := nowUTC()
	reason := ""
	if snapshot.Shallow {
		reason = "shallow_history"
	}
	_, err = tx.ExecContext(ctx, `UPDATE secret_history_scans
		SET status = 'running', total_objects = ?, updated_at = ?, snapshot_at = ?, reason = ?
		WHERE repo_id = ? AND generation = ? AND status = 'queued'`, snapshot.Total, now, now, reason, scan.RepoID, scan.Generation)
	if err != nil {
		return err
	}
	return tx.Commit()
}

func (s *Store) CheckpointSecretHistory(ctx context.Context, scan SecretHistoryScan, batch secretscan.HistoryBatch) (bool, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return false, err
	}
	defer tx.Rollback()
	active, err := s.lockActiveSecretHistoryRepository(ctx, tx, scan.RepoID)
	if err != nil || !active {
		return false, err
	}
	status, finished, reason := "running", "", scan.Reason
	now := nowUTC()
	done := batch.Checked == scan.TotalObjects
	if done {
		status, finished = "complete", now
		if reason == "" && scan.Skipped+batch.Skipped != 0 {
			reason = "object_size_limit"
		}
		if reason != "" {
			status = "partial"
		}
	}
	result, err := tx.ExecContext(ctx, `UPDATE secret_history_scans
		SET checked_objects = ?, skipped_objects = skipped_objects + ?, status = ?,
		    updated_at = ?, finished_at = ?, reason = ?, cleanup_pending = ?
		WHERE repo_id = ? AND generation = ? AND status = 'running' AND checked_objects = ?`,
		batch.Checked, batch.Skipped, status, now, finished, reason, done, scan.RepoID, scan.Generation, scan.Checked)
	if err != nil {
		return false, err
	}
	if n, err := result.RowsAffected(); err != nil || n == 0 {
		return false, err
	}
	for _, finding := range batch.Findings {
		_, err := tx.ExecContext(ctx, `INSERT INTO secret_history_findings (repo_id, generation, object_id, rule, kind, line)
			VALUES (?, ?, ?, ?, ?, ?)`, scan.RepoID, scan.Generation, finding.Object, finding.Rule, finding.Kind, finding.Line)
		if err != nil {
			return false, err
		}
	}
	if len(batch.Findings) != 0 {
		if _, err := tx.ExecContext(ctx, "UPDATE secret_history_scans SET finding_count = finding_count + ? WHERE repo_id = ?",
			len(batch.Findings), scan.RepoID); err != nil {
			return false, err
		}
	}
	return done, tx.Commit()
}

func (s *Store) lockActiveSecretHistoryRepository(ctx context.Context, tx *sql.Tx, repoID int64) (bool, error) {
	if err := s.lockAccountLifecycleShared(ctx, tx); err != nil {
		return false, err
	}
	if err := s.lockRepository(ctx, tx, repoID); err != nil {
		if errors.Is(err, ErrNotFound) {
			return false, nil
		}
		return false, err
	}
	var active bool
	err := tx.QueryRowContext(ctx, `SELECT deleted_at = '' FROM repos WHERE id = ?`, repoID).Scan(&active)
	return active, err
}

func (s *Store) FinishSecretHistory(ctx context.Context, scan SecretHistoryScan, status, reason string) error {
	now := nowUTC()
	_, err := s.db.ExecContext(ctx, `UPDATE secret_history_scans
		SET status = ?, reason = ?, updated_at = ?, finished_at = ?, cleanup_pending = 1
		WHERE repo_id = ? AND generation = ? AND status IN ('queued','running')`,
		status, reason, now, now, scan.RepoID, scan.Generation)
	return err
}

func (s *Store) ClearSecretHistoryCleanup(ctx context.Context, scan SecretHistoryScan) error {
	_, err := s.db.ExecContext(ctx, "UPDATE secret_history_scans SET cleanup_pending = 0 WHERE repo_id = ? AND generation = ?",
		scan.RepoID, scan.Generation)
	return err
}

func (s *Store) SecretHistoryReport(ctx context.Context, repoID int64, after string, limit int) (SecretHistoryScan, []secretscan.Finding, error) {
	var scan SecretHistoryScan
	rows, err := s.db.QueryContext(ctx, `WITH scan AS (SELECT `+secretHistoryColumns+` FROM secret_history_scans WHERE repo_id = ?),
		page AS (
		    SELECT f.object_id, f.rule, f.kind, f.line FROM secret_history_findings f
		    JOIN scan s ON f.repo_id = s.repo_id AND f.generation = s.generation
		    WHERE f.object_id > ? ORDER BY f.object_id LIMIT ?
		)
		SELECT scan.*, page.object_id, page.rule, page.kind, page.line
		FROM scan LEFT JOIN page ON TRUE ORDER BY page.object_id`, repoID, after, limit)
	if err != nil {
		return scan, nil, err
	}
	defer rows.Close()
	out := []secretscan.Finding{}
	for rows.Next() {
		var id, rule, kind sql.NullString
		var line sql.NullInt64
		if err := rows.Scan(append(scan.fields(), &id, &rule, &kind, &line)...); err != nil {
			return scan, nil, err
		}
		if id.Valid {
			out = append(out, secretscan.Finding{Object: id.String, Rule: rule.String, Kind: kind.String, Line: int(line.Int64)})
		}
	}
	if err := rows.Err(); err != nil {
		return scan, nil, err
	}
	if scan.RepoID == 0 {
		return scan, nil, ErrNotFound
	}
	return scan, out, nil
}
