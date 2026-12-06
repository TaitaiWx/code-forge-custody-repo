package store

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"strings"
	"time"
)

// ---- Password reset ----

const passwordResetTTL = 30 * time.Minute

type PasswordReset struct {
	Token     string
	UserID    int64
	CreatedAt time.Time
	ExpiresAt time.Time
	UsedAt    *time.Time
}

// CreatePasswordReset issues a one-shot, time-limited reset token.
// Returns the plaintext token (caller emails it).
func (s *Store) CreatePasswordReset(ctx context.Context, userID int64) (string, error) {
	return insertPasswordReset(ctx, s.db.ExecContext, userID)
}

// CreatePasswordResetForEmail checks that the caller's recipient address still
// belongs to the active account while issuing the token.
func (s *Store) CreatePasswordResetForEmail(ctx context.Context, userID int64, email string) (string, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return "", err
	}
	defer tx.Rollback()
	current, err := lockAccountEmail(ctx, tx, userID, true)
	if err != nil {
		return "", err
	}
	if current == "" || current != email {
		return "", ErrNotFound
	}
	tok, err := insertPasswordReset(ctx, tx.ExecContext, userID)
	if err != nil {
		return "", err
	}
	if err := tx.Commit(); err != nil {
		return "", err
	}
	return tok, nil
}

func insertPasswordReset(ctx context.Context, exec func(context.Context, string, ...any) (sql.Result, error), userID int64) (string, error) {
	tok := newSecretHex(24)
	now := nowUTC()
	exp := time.Now().UTC().Add(passwordResetTTL).Format(time.RFC3339Nano)
	if _, err := exec(ctx,
		`INSERT INTO password_resets (token, user_id, created_at, expires_at) VALUES (?, ?, ?, ?)`,
		tok, userID, now, exp); err != nil {
		return "", err
	}
	return tok, nil
}

// UpdateAccountEmail changes the verified address and revokes outstanding links
// for the previous address in the same transaction.
func (s *Store) UpdateAccountEmail(ctx context.Context, userID int64, email string) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	current, err := lockAccountEmail(ctx, tx, userID, false)
	if err != nil {
		return err
	}
	changed := current != email
	if _, err := tx.ExecContext(ctx, `UPDATE users SET email = ?, updated_at = ?,
		email_verified_at = CASE WHEN ? THEN NULL ELSE email_verified_at END WHERE id = ?`,
		email, nowUTC(), changed, userID); err != nil {
		return err
	}
	if changed {
		for _, query := range []string{
			`DELETE FROM email_verifications WHERE user_id = ? AND used_at IS NULL`,
			`DELETE FROM password_resets WHERE user_id = ? AND used_at IS NULL`,
		} {
			if _, err := tx.ExecContext(ctx, query, userID); err != nil {
				return err
			}
		}
	}
	return tx.Commit()
}

func lockAccountEmail(ctx context.Context, tx *sql.Tx, userID int64, forPasswordReset bool) (string, error) {
	// Writes take an account row lock in Postgres and the writer lock in SQLite.
	var email string
	err := tx.QueryRowContext(ctx, `UPDATE users SET updated_at = updated_at
		WHERE id = ? AND deleted_at = '' AND retired_at = ''
		  AND (NOT ? OR (auth_source <> 'ldap' AND auth_source NOT LIKE 'oidc:%'))
		RETURNING CAST(email AS TEXT)`, userID, forPasswordReset).Scan(&email)
	if errors.Is(err, sql.ErrNoRows) {
		return "", ErrNotFound
	}
	return email, err
}

// ChangeAccountPassword revokes pending password reset links in the same
// transaction that replaces the password checked by the caller.
func (s *Store) ChangeAccountPassword(ctx context.Context, id int64, oldHash, newHash string) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	result, err := tx.ExecContext(ctx, `UPDATE users SET password_hash = ?, updated_at = ?
		WHERE id = ? AND password_hash = ? AND deleted_at = '' AND retired_at = ''`,
		newHash, nowUTC(), id, oldHash)
	if err != nil {
		return err
	}
	updated, err := result.RowsAffected()
	if err != nil {
		return err
	}
	if updated == 0 {
		return ErrNotFound
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM password_resets WHERE user_id = ? AND used_at IS NULL`, id); err != nil {
		return err
	}
	return tx.Commit()
}

// ConsumePasswordReset validates token, marks used, and updates the user's password.
// Returns the user ID on success.
func (s *Store) ConsumePasswordReset(ctx context.Context, token, newPassword string) (int64, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT user_id, expires_at, used_at FROM password_resets WHERE token = ?`, token)
	var userID int64
	var expires string
	var usedAt sql.NullString
	if err := row.Scan(&userID, &expires, &usedAt); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return 0, errors.New("invalid or expired token")
		}
		return 0, err
	}
	if usedAt.Valid {
		return 0, errors.New("token already used")
	}
	if exp := parseTime(expires); time.Now().UTC().After(exp) {
		return 0, errors.New("token expired")
	}
	hash, err := HashPassword(newPassword)
	if err != nil {
		return 0, err
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	at := nowUTC()
	updated, err := tx.ExecContext(ctx, `UPDATE users SET password_hash = ?, updated_at = ?
		WHERE id = ? AND deleted_at = '' AND retired_at = ''
		  AND auth_source <> 'ldap' AND auth_source NOT LIKE 'oidc:%'`, hash, at, userID)
	if err != nil {
		return 0, err
	}
	if n, err := updated.RowsAffected(); err != nil {
		return 0, err
	} else if n != 1 {
		return 0, errors.New("invalid or expired token")
	}
	// Recheck after locking the user. Concurrent password changes may revoke
	// this token while the new password is being hashed.
	claimAt := nowUTC()
	claimed, err := tx.ExecContext(ctx, `UPDATE password_resets SET used_at = ?
		WHERE token = ? AND user_id = ? AND used_at IS NULL AND rtrim(expires_at, 'Z') > ?`,
		claimAt, token, userID, strings.TrimSuffix(claimAt, "Z"))
	if err != nil {
		return 0, err
	}
	if n, err := claimed.RowsAffected(); err != nil {
		return 0, err
	} else if n != 1 {
		return 0, errors.New("invalid or expired token")
	}
	// Wipe sessions on password reset (force re-login everywhere).
	for _, query := range []string{
		`DELETE FROM sessions WHERE user_id = ?`,
		`DELETE FROM auth_challenges WHERE user_id = ? AND kind IN ('totp-login', 'ldap-totp-login')`,
		`DELETE FROM password_resets WHERE user_id = ? AND used_at IS NULL`,
	} {
		if _, err := tx.ExecContext(ctx, query, userID); err != nil {
			return 0, err
		}
	}
	return userID, tx.Commit()
}

// ---- Email verification ----

const emailVerifyTTL = 24 * time.Hour

func (s *Store) CreateEmailVerification(ctx context.Context, userID int64, email string) (string, error) {
	tok := newSecretHex(24)
	now := nowUTC()
	exp := time.Now().UTC().Add(emailVerifyTTL).Format(time.RFC3339Nano)
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO email_verifications (token, user_id, email, created_at, expires_at) VALUES (?, ?, ?, ?, ?)`,
		tok, userID, email, now, exp)
	if err != nil {
		return "", err
	}
	return tok, nil
}

// ConsumeEmailVerification marks user's email_verified_at if the token is
// still valid AND the email on the token matches the user's current email.
func (s *Store) ConsumeEmailVerification(ctx context.Context, token string) error {
	row := s.db.QueryRowContext(ctx,
		`SELECT user_id, email, expires_at, used_at FROM email_verifications WHERE token = ?`, token)
	var userID int64
	var email, expires string
	var used sql.NullString
	if err := row.Scan(&userID, &email, &expires, &used); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return errors.New("invalid token")
		}
		return err
	}
	if used.Valid {
		return errors.New("token already used")
	}
	if time.Now().UTC().After(parseTime(expires)) {
		return errors.New("token expired")
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	at := nowUTC()
	updated, err := tx.ExecContext(ctx,
		`UPDATE users SET email_verified_at = ? WHERE id = ? AND email = ?
		  AND deleted_at = '' AND retired_at = ''`, at, userID, email)
	if err != nil {
		return err
	}
	if n, err := updated.RowsAffected(); err != nil {
		return err
	} else if n != 1 {
		return errors.New("invalid or expired token")
	}
	claimAt := nowUTC()
	claimed, err := tx.ExecContext(ctx, `UPDATE email_verifications SET used_at = ?
		WHERE token = ? AND user_id = ? AND used_at IS NULL AND rtrim(expires_at, 'Z') > ?`,
		claimAt, token, userID, strings.TrimSuffix(claimAt, "Z"))
	if err != nil {
		return err
	}
	if n, err := claimed.RowsAffected(); err != nil {
		return err
	} else if n != 1 {
		return errors.New("invalid or expired token")
	}
	return tx.Commit()
}

// EmailVerifiedAt reads the verified flag for a user (used by /me).
func (s *Store) EmailVerifiedAt(ctx context.Context, userID int64) (*time.Time, error) {
	var s_ sql.NullString
	if err := s.db.QueryRowContext(ctx,
		`SELECT email_verified_at FROM users WHERE id = ?`, userID).Scan(&s_); err != nil {
		return nil, err
	}
	if !s_.Valid || s_.String == "" {
		return nil, nil
	}
	t := parseTime(s_.String)
	return &t, nil
}

// ---- TOTP recovery codes ----

// GenerateTOTPRecoveryCodes wipes any existing codes for userID and creates
// 10 fresh ones. Returns the plaintext codes (10 strings, dash-formatted).
// Caller must show them to the user *once* — only hashes are stored.
func (s *Store) GenerateTOTPRecoveryCodes(ctx context.Context, userID int64) ([]string, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `DELETE FROM totp_recovery_codes WHERE user_id = ?`, userID); err != nil {
		return nil, err
	}
	out := make([]string, 0, 10)
	now := nowUTC()
	for i := 0; i < 10; i++ {
		code := newRecoveryCode()
		hash := sha256Hex(code)
		if _, err := tx.ExecContext(ctx,
			`INSERT INTO totp_recovery_codes (user_id, code_hash, created_at) VALUES (?, ?, ?)`,
			userID, hash, now); err != nil {
			return nil, err
		}
		out = append(out, code)
	}
	return out, tx.Commit()
}

// ConsumeTOTPRecoveryCode marks a code as used if it belongs to userID and
// hasn't been spent. Returns true on success (code accepted).
func (s *Store) ConsumeTOTPRecoveryCode(ctx context.Context, userID int64, code string) bool {
	hash := sha256Hex(code)
	res, err := s.db.ExecContext(ctx,
		`UPDATE totp_recovery_codes SET used_at = ? WHERE user_id = ? AND code_hash = ? AND used_at IS NULL`,
		nowUTC(), userID, hash)
	if err != nil {
		return false
	}
	n, _ := res.RowsAffected()
	return n > 0
}

// CountTOTPRecoveryCodes returns (unused, total) for the user's codes.
func (s *Store) CountTOTPRecoveryCodes(ctx context.Context, userID int64) (int, int) {
	var unused, total int
	_ = s.db.QueryRowContext(ctx,
		`SELECT COALESCE(SUM(CASE WHEN used_at IS NULL THEN 1 ELSE 0 END), 0), COUNT(*) FROM totp_recovery_codes WHERE user_id = ?`,
		userID).Scan(&unused, &total)
	return unused, total
}

// ---- helpers ----

func newSecretHex(n int) string {
	b := make([]byte, n)
	_, _ = rand.Read(b)
	return hex.EncodeToString(b)
}

func sha256Hex(s string) string {
	sum := sha256.Sum256([]byte(s))
	return hex.EncodeToString(sum[:])
}

// newRecoveryCode generates a "XXXX-XXXX-XXXX" alphanumeric code.
func newRecoveryCode() string {
	const alpha = "ABCDEFGHJKMNPQRSTUVWXYZ23456789" // omit ambiguous I/O/0/1
	b := make([]byte, 12)
	_, _ = rand.Read(b)
	out := make([]byte, 0, 14)
	for i, x := range b {
		out = append(out, alpha[int(x)%len(alpha)])
		if i == 3 || i == 7 {
			out = append(out, '-')
		}
	}
	return string(out)
}

func truncErr(s string) string {
	const max = 500
	s = strings.TrimSpace(s)
	if len(s) > max {
		return s[:max] + "…"
	}
	return s
}
