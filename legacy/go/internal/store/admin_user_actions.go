package store

import "context"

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
	res, err := tx.ExecContext(ctx, `UPDATE users SET password_hash = ?, updated_at = ? WHERE id = ? AND retired_at = ''`, hash, nowUTC(), userID)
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
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := lockAccountChanges(ctx, tx); err != nil {
		return err
	}
	if !admin {
		if _, err := loadRemovableAccount(ctx, tx, userID); err != nil {
			return err
		}
	}
	res, err := tx.ExecContext(ctx, `UPDATE users SET is_admin = ? WHERE id = ? AND deleted_at = ''`, boolToInt(admin), userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return tx.Commit()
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
		 FROM users WHERE deleted_at = '' AND (username LIKE ? OR email LIKE ?)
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
