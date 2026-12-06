package store

import (
	"context"
	"errors"
)

var ErrSetupComplete = errors.New("setup already complete")

// CreateInitialAdmin connects the empty-instance check and first account insert
// under the same database lock, including when more than one server starts.
func (s *Store) CreateInitialAdmin(ctx context.Context, username, email, password string) (int64, error) {
	if username == "" || email == "" || len(password) < 8 {
		return 0, errors.New("username, email and a password of at least 8 characters are required")
	}
	hash, err := HashPassword(password)
	if err != nil {
		return 0, err
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer func() { _ = tx.Rollback() }()

	lockQuery := "UPDATE users SET id = id WHERE 1 = 0"
	if s.isPostgres() {
		lockQuery = "LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE"
	}
	if _, err := tx.ExecContext(ctx, lockQuery); err != nil {
		return 0, err
	}
	var occupied int
	if err := tx.QueryRowContext(ctx, "SELECT CASE WHEN EXISTS (SELECT 1 FROM users) THEN 1 ELSE 0 END").Scan(&occupied); err != nil {
		return 0, err
	}
	if occupied != 0 {
		return 0, ErrSetupComplete
	}
	id, err := insertUser(ctx, tx, username, email, hash, true)
	if err != nil {
		return 0, err
	}
	return id, tx.Commit()
}
