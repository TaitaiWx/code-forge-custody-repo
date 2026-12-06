package store

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"time"
)

var ErrPushMirrorLimit = errors.New("a repository can have at most 10 push mirrors")
var ErrPushMirrorExists = errors.New("this repository already has a mirror for that destination")

type PushMirror struct {
	ID                int64             `json:"id"`
	RepoID            int64             `json:"-"`
	URL               string            `json:"url"`
	Username          string            `json:"username"`
	Credential        string            `json:"-"`
	HasCredential     bool              `json:"has_credential"`
	Enabled           bool              `json:"enabled"`
	PruneDeleted      bool              `json:"prune_deleted"`
	OverwriteDiverged bool              `json:"overwrite_diverged"`
	Status            string            `json:"status"`
	LastError         string            `json:"last_error,omitempty"`
	LastStartedAt     string            `json:"last_started_at,omitempty"`
	LastSuccessAt     string            `json:"last_success_at,omitempty"`
	DueAtMS           int64             `json:"next_run_at_ms"`
	Generation        int64             `json:"-"`
	Failures          int               `json:"-"`
	SyncedRefs        map[string]string `json:"-"`
}

type PushMirrorWork struct{ ID, RepoID int64 }

const pushMirrorCols = `id, repo_id, url, username, credential, enabled, prune_deleted, overwrite_diverged,
  status, last_error, last_started_at, last_success_at, due_at_ms, requested_generation, failures, synced_refs`

func scanPushMirror(row rowScanner) (*PushMirror, error) {
	var m PushMirror
	var synced string
	err := row.Scan(&m.ID, &m.RepoID, &m.URL, &m.Username, &m.Credential, &m.Enabled, &m.PruneDeleted,
		&m.OverwriteDiverged, &m.Status, &m.LastError, &m.LastStartedAt, &m.LastSuccessAt, &m.DueAtMS, &m.Generation, &m.Failures, &synced)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	m.HasCredential = m.Credential != ""
	if err := json.Unmarshal([]byte(synced), &m.SyncedRefs); err != nil {
		return nil, err
	}
	return &m, nil
}

func (s *Store) ListPushMirrors(ctx context.Context, repoID int64) ([]*PushMirror, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT `+pushMirrorCols+` FROM repo_push_mirrors WHERE repo_id = ? ORDER BY id`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*PushMirror{}
	for rows.Next() {
		m, err := scanPushMirror(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, m)
	}
	return out, rows.Err()
}

func (s *Store) CreatePushMirror(ctx context.Context, m *PushMirror) (int64, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	if err := s.lockRepository(ctx, tx, m.RepoID); err != nil {
		return 0, err
	}
	var active bool
	if err := tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM repos WHERE id = ? AND deleted_at = '')`, m.RepoID).Scan(&active); err != nil {
		return 0, err
	}
	if !active {
		return 0, ErrNotFound
	}
	var count int
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM repo_push_mirrors WHERE repo_id = ?`, m.RepoID).Scan(&count); err != nil {
		return 0, err
	}
	if count >= 10 {
		return 0, ErrPushMirrorLimit
	}
	status := "pending"
	if !m.Enabled {
		status = "paused"
	}
	id, err := insertID(ctx, tx, `INSERT INTO repo_push_mirrors(repo_id, url, username, credential, enabled, status, prune_deleted, overwrite_diverged)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?) ON CONFLICT(repo_id, url) DO NOTHING`, m.RepoID, m.URL, m.Username, m.Credential,
		boolToInt(m.Enabled), status, boolToInt(m.PruneDeleted), boolToInt(m.OverwriteDiverged))
	if errors.Is(err, sql.ErrNoRows) {
		return 0, ErrPushMirrorExists
	}
	if err != nil {
		return 0, err
	}
	return id, tx.Commit()
}

func (s *Store) GetPushMirror(ctx context.Context, repoID, id int64) (*PushMirror, error) {
	return scanPushMirror(s.db.QueryRowContext(ctx, `SELECT `+pushMirrorCols+` FROM repo_push_mirrors WHERE repo_id = ? AND id = ?`, repoID, id))
}

// UpdatePushMirror and DeletePushMirror run under the same mirror lock used by
// the synchronizer, so completed settings changes fence subsequent attempts.
func (s *Store) UpdatePushMirror(ctx context.Context, m *PushMirror) error {
	status := "pending"
	if !m.Enabled {
		status = "paused"
	}
	return checkMirrorRow(s.db.ExecContext(ctx, `UPDATE repo_push_mirrors SET username = ?, credential = ?, enabled = ?,
		prune_deleted = ?, overwrite_diverged = ?, status = ?, last_error = '', failures = 0, due_at_ms = 0,
		requested_generation = requested_generation + 1 WHERE repo_id = ? AND id = ?`, m.Username, m.Credential,
		boolToInt(m.Enabled), boolToInt(m.PruneDeleted), boolToInt(m.OverwriteDiverged), status, m.RepoID, m.ID))
}

func (s *Store) DeletePushMirror(ctx context.Context, repoID, id int64) error {
	return checkMirrorRow(s.db.ExecContext(ctx, `DELETE FROM repo_push_mirrors WHERE repo_id = ? AND id = ?`, repoID, id))
}

func (s *Store) SchedulePushMirrors(ctx context.Context, repoID int64, event string, now time.Time) error {
	due := now.Add(2 * time.Second).UnixMilli()
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if event != "" {
		result, err := tx.ExecContext(ctx, `INSERT INTO push_mirror_event_receipts (repo_id, event_id)
			SELECT ?, ? WHERE EXISTS (SELECT 1 FROM repo_push_mirrors WHERE repo_id = ? AND enabled = 1)
			ON CONFLICT(repo_id, event_id) DO NOTHING`, repoID, event, repoID)
		if err != nil {
			return err
		}
		if inserted, err := result.RowsAffected(); err != nil {
			return err
		} else if inserted == 0 {
			return tx.Commit()
		}
	}
	if _, err := tx.ExecContext(ctx, `UPDATE repo_push_mirrors SET requested_generation = requested_generation + 1,
		due_at_ms = CASE WHEN status IN ('success', 'diverged') AND requested_generation = completed_generation AND due_at_ms > ?
			THEN ? ELSE due_at_ms END,
		status = CASE WHEN status IN ('success', 'diverged') THEN 'pending' ELSE status END,
		last_push_event = CASE WHEN ? = '' THEN last_push_event ELSE ? END
		WHERE repo_id = ? AND enabled = 1 AND (? = '' OR last_push_event <> ?)`, due, due, event, event, repoID, event, event); err != nil {
		return err
	}
	return tx.Commit()
}

func (s *Store) RequestPushMirrorSync(ctx context.Context, repoID, id int64) error {
	return checkMirrorRow(s.db.ExecContext(ctx, `UPDATE repo_push_mirrors SET requested_generation = requested_generation + 1,
		due_at_ms = 0, status = CASE WHEN status = 'running' THEN status ELSE 'pending' END
		WHERE repo_id = ? AND id = ? AND enabled = 1`, repoID, id))
}

func (s *Store) DuePushMirrors(ctx context.Context, now time.Time, limit int) ([]PushMirrorWork, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT m.id, m.repo_id FROM repo_push_mirrors m JOIN repos r ON r.id = m.repo_id
		WHERE m.enabled = 1 AND m.due_at_ms <= ? AND r.deleted_at = '' AND r.is_archived = 0 ORDER BY m.due_at_ms, m.id LIMIT ?`,
		now.UnixMilli(), limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var result []PushMirrorWork
	for rows.Next() {
		var row PushMirrorWork
		if err := rows.Scan(&row.ID, &row.RepoID); err != nil {
			return nil, err
		}
		result = append(result, row)
	}
	return result, rows.Err()
}

func (s *Store) StartPushMirror(ctx context.Context, id int64) error {
	return checkMirrorRow(s.db.ExecContext(ctx, `UPDATE repo_push_mirrors SET status = 'running', last_started_at = ?
		WHERE id = ? AND enabled = 1`, nowUTC(), id))
}

// SavePushMirrorRefs records only observed or successfully published refs.
// Interrupted attempts can retry without treating an unconfirmed ref as owned.
func (s *Store) SavePushMirrorRefs(ctx context.Context, id int64, refs map[string]string) error {
	data, err := json.Marshal(refs)
	if err != nil {
		return err
	}
	return checkMirrorRow(s.db.ExecContext(ctx, `UPDATE repo_push_mirrors SET synced_refs = ? WHERE id = ?`, string(data), id))
}

func (s *Store) FinishPushMirror(ctx context.Context, m *PushMirror, status, reason string, next time.Time) error {
	return checkMirrorRow(s.db.ExecContext(ctx, `UPDATE repo_push_mirrors SET
		status = CASE WHEN requested_generation > ? AND ? IN ('success', 'diverged') THEN 'pending' ELSE ? END, last_error = ?,
		last_success_at = CASE WHEN ? = 'success' THEN ? ELSE last_success_at END,
		failures = CASE WHEN ? = 'success' THEN 0 ELSE failures + 1 END,
		completed_generation = ?, due_at_ms = CASE WHEN requested_generation > ? AND ? IN ('success', 'diverged') THEN 0 ELSE CAST(? AS BIGINT) END
		WHERE id = ? AND enabled = 1`, m.Generation, status, status, reason, status, nowUTC(), status, m.Generation, m.Generation,
		status, next.UnixMilli(), m.ID))
}

func checkMirrorRow(result sql.Result, err error) error {
	if err != nil {
		return err
	}
	n, err := result.RowsAffected()
	if err == nil && n == 0 {
		return ErrNotFound
	}
	return err
}
