package store

import (
	"context"
	"database/sql"
	"encoding/json"
	"time"
)

// --- stars ---

func (s *Store) Star(ctx context.Context, userID, repoID int64) error {
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO stars (user_id, repo_id, created_at) VALUES (?, ?, ?)
		 ON CONFLICT (user_id, repo_id) DO NOTHING`, userID, repoID, nowUTC())
	return err
}

func (s *Store) Unstar(ctx context.Context, userID, repoID int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM stars WHERE user_id = ? AND repo_id = ?`, userID, repoID)
	return err
}

func (s *Store) IsStarred(ctx context.Context, userID, repoID int64) bool {
	if userID == 0 {
		return false
	}
	var n int
	_ = s.db.QueryRowContext(ctx, `SELECT 1 FROM stars WHERE user_id = ? AND repo_id = ?`, userID, repoID).Scan(&n)
	return n == 1
}

func (s *Store) StarCount(ctx context.Context, repoID int64) int {
	var n int
	_ = s.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM stars WHERE repo_id = ?`, repoID).Scan(&n)
	return n
}

// ListStarredRepos returns repos starred by the user, with owner usernames joined.
func (s *Store) ListStarredRepos(ctx context.Context, userID int64) ([]*Repo, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT r.id, r.owner_id, COALESCE(o.name, u.username) AS namespace, r.org_id, r.name, r.description, r.is_private, r.is_archived,
		       r.wiki_enabled, r.parent_id, r.default_branch, r.created_at, r.updated_at
		FROM stars s
		JOIN repos r ON r.id = s.repo_id
		JOIN users u ON u.id = r.owner_id
		LEFT JOIN orgs o ON o.id = r.org_id
		WHERE s.user_id = ?
		ORDER BY s.created_at DESC`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Repo{}
	for rows.Next() {
		r, err := scanRepo(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, r)
	}
	return out, rows.Err()
}

// --- activity log ---

type Activity struct {
	ID        int64
	RepoID    *int64
	ActorID   *int64
	ActorName string
	Kind      string
	Payload   map[string]any
	CreatedAt time.Time
}

func (s *Store) RecordActivity(ctx context.Context, repoID, actorID int64, kind string, payload map[string]any) {
	_ = s.PersistActivity(ctx, repoID, actorID, kind, payload)
}

// PersistActivity lets a caller with a durable source retry database errors.
func (s *Store) PersistActivity(ctx context.Context, repoID, actorID int64, kind string, payload map[string]any) error {
	body, err := json.Marshal(payload)
	if err != nil {
		return err
	}
	var rid, aid sql.NullInt64
	if repoID != 0 {
		rid = sql.NullInt64{Valid: true, Int64: repoID}
	}
	if actorID != 0 {
		aid = sql.NullInt64{Valid: true, Int64: actorID}
	}
	_, err = s.db.ExecContext(ctx,
		`INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at, push_event_key)
		VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(push_event_key) DO NOTHING`,
		rid, aid, kind, string(body), nowUTC(), pushEventKey(ctx, kind))
	return err
}

func (s *Store) ListRepoActivity(ctx context.Context, repoID int64, limit int) ([]*Activity, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	rows, err := s.db.QueryContext(ctx, `
		SELECT a.id, a.repo_id, a.actor_id, COALESCE(u.username, ''), a.kind, a.payload, a.created_at
		FROM activity_log a
		LEFT JOIN users u ON u.id = a.actor_id
		WHERE a.repo_id = ?
		ORDER BY a.created_at DESC LIMIT ?`, repoID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanActivityRows(rows)
}

func (s *Store) ListUserActivity(ctx context.Context, actorID, viewerID int64, viewerIsAdmin bool, limit int) ([]*Activity, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	args := append([]any{actorID}, repoViewerArgs(viewerID, viewerIsAdmin)...)
	rows, err := s.db.QueryContext(ctx, `
		SELECT a.id, a.repo_id, a.actor_id, u.username, a.kind, a.payload, a.created_at
		FROM activity_log a JOIN users u ON u.id = a.actor_id
		LEFT JOIN repos r ON r.id = a.repo_id
		WHERE a.actor_id = ? AND (a.repo_id IS NULL OR (r.deleted_at = '' AND `+readableRepo+`))
		ORDER BY a.created_at DESC LIMIT ?`, append(args, limit)...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	return scanActivityRows(rows)
}

func scanActivityRows(rows *sql.Rows) ([]*Activity, error) {
	out := []*Activity{}
	for rows.Next() {
		var a Activity
		var rid, aid sql.NullInt64
		var payload, created string
		if err := rows.Scan(&a.ID, &rid, &aid, &a.ActorName, &a.Kind, &payload, &created); err != nil {
			return nil, err
		}
		if rid.Valid {
			r := rid.Int64
			a.RepoID = &r
		}
		if aid.Valid {
			id := aid.Int64
			a.ActorID = &id
		}
		_ = json.Unmarshal([]byte(payload), &a.Payload)
		a.CreatedAt = parseTime(created)
		out = append(out, &a)
	}
	return out, rows.Err()
}

// SetArchived toggles the archived flag.
func (s *Store) SetArchived(ctx context.Context, repoID int64, archived bool) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE repos SET is_archived = ?, updated_at = ? WHERE id = ?`,
		boolToInt(archived), nowUTC(), repoID)
	return err
}
