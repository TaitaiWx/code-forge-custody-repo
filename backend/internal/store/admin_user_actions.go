package store

import (
	"context"
	"errors"
)

// SetUserPassword updates the password hash for a user (admin reset path).
func (s *Store) SetUserPassword(ctx context.Context, userID int64, newPassword string) error {
	hash, err := HashPassword(newPassword)
	if err != nil {
		return err
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	res, err := tx.ExecContext(ctx, `UPDATE users SET password_hash = ? WHERE id = ?`, hash, userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	// Wipe sessions so the user is forced to re-login with the new password.
	if _, err := tx.ExecContext(ctx, `DELETE FROM sessions WHERE user_id = ?`, userID); err != nil {
		return err
	}
	return tx.Commit()
}

// SetUserAdmin toggles the is_admin flag.
// Refuses to demote the last remaining admin (anti-lockout).
func (s *Store) SetUserAdmin(ctx context.Context, userID int64, admin bool) error {
	if !admin {
		var n int
		if err := s.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM users WHERE is_admin = 1`).Scan(&n); err != nil {
			return err
		}
		if n <= 1 {
			// Check whether the user we're trying to demote IS that lone admin.
			var isAdmin int
			_ = s.db.QueryRowContext(ctx, `SELECT is_admin FROM users WHERE id = ?`, userID).Scan(&isAdmin)
			if isAdmin == 1 {
				return errors.New("cannot demote the last remaining admin")
			}
		}
	}
	res, err := s.db.ExecContext(ctx, `UPDATE users SET is_admin = ? WHERE id = ?`, boolToInt(admin), userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// DisableTOTP wipes the secret + recovery codes for a user (admin rescue
// path: user lost phone AND lost recovery codes).
func (s *Store) DisableTOTP(ctx context.Context, userID int64) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx,
		`UPDATE users SET totp_secret = '', totp_enabled = 0 WHERE id = ?`, userID); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx,
		`DELETE FROM totp_recovery_codes WHERE user_id = ?`, userID); err != nil {
		return err
	}
	return tx.Commit()
}

// SearchUsers returns up to `limit` users whose username or email contains q
// (case-insensitive). Used by the reviewer/collaborator autocomplete.
func (s *Store) SearchUsers(ctx context.Context, q string, limit int) ([]*User, error) {
	if q == "" {
		return nil, nil
	}
	if limit <= 0 || limit > 50 {
		limit = 10
	}
	pat := "%" + q + "%"
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, username, email, '', is_admin, created_at, COALESCE(updated_at, created_at)
		 FROM users WHERE username LIKE ? OR email LIKE ?
		 ORDER BY username LIMIT ?`,
		pat, pat, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*User{}
	for rows.Next() {
		var u User
		var created, updated string
		var isAdmin int
		if err := rows.Scan(&u.ID, &u.Username, &u.Email, &u.PasswordHash, &isAdmin, &created, &updated); err != nil {
			return nil, err
		}
		u.IsAdmin = isAdmin != 0
		u.CreatedAt = parseTime(created)
		u.UpdatedAt = parseTime(updated)
		out = append(out, &u)
	}
	return out, rows.Err()
}
