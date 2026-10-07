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
	tok := newSecretHex(24)
	now := nowUTC()
	exp := time.Now().UTC().Add(passwordResetTTL).Format(time.RFC3339Nano)
	if _, err := s.db.ExecContext(ctx,
		`INSERT INTO password_resets (token, user_id, created_at, expires_at) VALUES (?, ?, ?, ?)`,
		tok, userID, now, exp); err != nil {
		return "", err
	}
	return tok, nil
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
	if _, err := tx.ExecContext(ctx, `UPDATE users SET password_hash = ? WHERE id = ?`, hash, userID); err != nil {
		return 0, err
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE password_resets SET used_at = ? WHERE token = ?`, nowUTC(), token); err != nil {
		return 0, err
	}
	// Wipe sessions on password reset (force re-login everywhere).
	if _, err := tx.ExecContext(ctx, `DELETE FROM sessions WHERE user_id = ?`, userID); err != nil {
		return 0, err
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
	if _, err := tx.ExecContext(ctx,
		`UPDATE users SET email_verified_at = ? WHERE id = ? AND email = ?`,
		nowUTC(), userID, email); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx,
		`UPDATE email_verifications SET used_at = ? WHERE token = ?`,
		nowUTC(), token); err != nil {
		return err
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

// ---- Webhook delivery queue ----

type WebhookDelivery struct {
	ID         int64
	WebhookID  int64
	RepoID     int64
	Event      string
	Payload    string
	Status     string
	Attempts   int
	AttemptMax int
	NextRunAt  time.Time
	LastStatus int
	LastError  string
	CreatedAt  time.Time
	FinishedAt *time.Time
}

// EnqueueWebhookDelivery creates a row in webhook_deliveries to be picked up
// by the dispatcher worker. payload is the raw JSON body to POST.
func (s *Store) EnqueueWebhookDelivery(ctx context.Context, webhookID, repoID int64, event, payload string) (int64, error) {
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO webhook_deliveries
		   (webhook_id, repo_id, event, payload, status, attempts, attempt_max, next_run_at, created_at)
		 VALUES (?, ?, ?, ?, 'pending', 0, 5, ?, ?)`,
		webhookID, repoID, event, payload, now, now)
	if err != nil {
		return 0, err
	}
	return res.LastInsertId()
}

// PickPendingDeliveries returns up to N deliveries whose next_run_at <= now.
func (s *Store) PickPendingDeliveries(ctx context.Context, limit int) ([]*WebhookDelivery, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, webhook_id, repo_id, event, payload, status, attempts, attempt_max, next_run_at,
		        last_status, last_error, created_at, finished_at
		 FROM webhook_deliveries
		 WHERE status = 'pending' AND next_run_at <= ?
		 ORDER BY next_run_at ASC LIMIT ?`,
		nowUTC(), limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*WebhookDelivery
	for rows.Next() {
		d := &WebhookDelivery{}
		var nextRun, created string
		var fin sql.NullString
		if err := rows.Scan(&d.ID, &d.WebhookID, &d.RepoID, &d.Event, &d.Payload, &d.Status,
			&d.Attempts, &d.AttemptMax, &nextRun, &d.LastStatus, &d.LastError, &created, &fin); err != nil {
			return nil, err
		}
		d.NextRunAt = parseTime(nextRun)
		d.CreatedAt = parseTime(created)
		if fin.Valid {
			t := parseTime(fin.String)
			d.FinishedAt = &t
		}
		out = append(out, d)
	}
	return out, rows.Err()
}

// MarkDeliverySuccess closes a delivery as success.
func (s *Store) MarkDeliverySuccess(ctx context.Context, id int64, status int) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE webhook_deliveries SET status='success', last_status=?, attempts=attempts+1, finished_at=? WHERE id=?`,
		status, nowUTC(), id)
	return err
}

// MarkDeliveryRetry bumps attempts, sets next_run_at, or marks failed if max reached.
func (s *Store) MarkDeliveryRetry(ctx context.Context, id int64, status int, errMsg string, nextRunAt time.Time, exhausted bool) error {
	if exhausted {
		_, err := s.db.ExecContext(ctx,
			`UPDATE webhook_deliveries SET status='failed', last_status=?, last_error=?, attempts=attempts+1, finished_at=? WHERE id=?`,
			status, truncErr(errMsg), nowUTC(), id)
		return err
	}
	_, err := s.db.ExecContext(ctx,
		`UPDATE webhook_deliveries SET status='pending', last_status=?, last_error=?, attempts=attempts+1, next_run_at=? WHERE id=?`,
		status, truncErr(errMsg), nextRunAt.UTC().Format(time.RFC3339Nano), id)
	return err
}

// ListDeliveriesForWebhook returns the most recent N delivery rows.
func (s *Store) ListDeliveriesForWebhook(ctx context.Context, webhookID int64, limit int) ([]*WebhookDelivery, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, webhook_id, repo_id, event, payload, status, attempts, attempt_max, next_run_at,
		        last_status, last_error, created_at, finished_at
		 FROM webhook_deliveries WHERE webhook_id = ? ORDER BY created_at DESC LIMIT ?`,
		webhookID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*WebhookDelivery
	for rows.Next() {
		d := &WebhookDelivery{}
		var nextRun, created string
		var fin sql.NullString
		if err := rows.Scan(&d.ID, &d.WebhookID, &d.RepoID, &d.Event, &d.Payload, &d.Status,
			&d.Attempts, &d.AttemptMax, &nextRun, &d.LastStatus, &d.LastError, &created, &fin); err != nil {
			return nil, err
		}
		d.NextRunAt = parseTime(nextRun)
		d.CreatedAt = parseTime(created)
		if fin.Valid {
			t := parseTime(fin.String)
			d.FinishedAt = &t
		}
		out = append(out, d)
	}
	return out, rows.Err()
}

// LookupWebhook returns the URL/secret/events for delivery worker to use.
func (s *Store) LookupWebhook(ctx context.Context, id int64) (*Webhook, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, repo_id, url, secret, events, active, created_at, last_status, last_at, COALESCE(transformer, 'raw') FROM webhooks WHERE id = ?`, id)
	return scanWebhook(row)
}

// PruneOldDeliveries deletes webhook_deliveries rows older than `olderThan`
// that have terminated (status != pending). Returns rows removed.
// Run periodically from the dispatcher loop so the table doesn't grow forever.
func (s *Store) PruneOldDeliveries(ctx context.Context, olderThan time.Duration) (int64, error) {
	cutoff := time.Now().Add(-olderThan).UTC().Format(time.RFC3339Nano)
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM webhook_deliveries
		 WHERE status != 'pending' AND COALESCE(finished_at, created_at) < ?`,
		cutoff)
	if err != nil {
		return 0, err
	}
	n, _ := res.RowsAffected()
	return n, nil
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
