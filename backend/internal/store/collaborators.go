package store

import (
	"context"
	"database/sql"
	"errors"
)

type Collaborator struct {
	UserID   int64
	Username string
	Perm     string // 'read' | 'write' | 'admin'
}

func (s *Store) AddCollaborator(ctx context.Context, repoID, userID int64, perm string) error {
	if perm == "" {
		perm = "write"
	}
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO repo_collaborators (repo_id, user_id, perm, created_at) VALUES (?, ?, ?, ?)
		 ON CONFLICT(repo_id, user_id) DO UPDATE SET perm = excluded.perm`,
		repoID, userID, perm, nowUTC())
	return err
}

func (s *Store) RemoveCollaborator(ctx context.Context, repoID, userID int64) error {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM repo_collaborators WHERE repo_id = ? AND user_id = ?`, repoID, userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) ListCollaborators(ctx context.Context, repoID int64) ([]*Collaborator, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT c.user_id, u.username, c.perm
		FROM repo_collaborators c JOIN users u ON u.id = c.user_id
		WHERE c.repo_id = ?
		ORDER BY u.username`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Collaborator{}
	for rows.Next() {
		var c Collaborator
		if err := rows.Scan(&c.UserID, &c.Username, &c.Perm); err != nil {
			return nil, err
		}
		out = append(out, &c)
	}
	return out, rows.Err()
}

func (s *Store) GetCollaborator(ctx context.Context, repoID, userID int64) (*Collaborator, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT c.user_id, u.username, c.perm
		FROM repo_collaborators c JOIN users u ON u.id = c.user_id
		WHERE c.repo_id = ? AND c.user_id = ?`, repoID, userID)
	var c Collaborator
	err := row.Scan(&c.UserID, &c.Username, &c.Perm)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	return &c, nil
}
