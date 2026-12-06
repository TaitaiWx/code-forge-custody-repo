package store

import (
	"context"
)

// RecordUserLogin stamps users.last_login_at = now for the given user.
// Best-effort; errors are returned but ignored by callers.
func (s *Store) RecordUserLogin(ctx context.Context, userID int64) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE users SET last_login_at = ? WHERE id = ?`, nowUTC(), userID)
	return err
}

// LastLoginAt returns "" when never logged in, otherwise an RFC3339 string.
func (s *Store) LastLoginAt(ctx context.Context, userID int64) string {
	var s_ string
	_ = s.db.QueryRowContext(ctx, `SELECT COALESCE(last_login_at, '') FROM users WHERE id = ?`, userID).Scan(&s_)
	return s_
}
