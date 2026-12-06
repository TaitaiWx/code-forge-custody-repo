package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"errors"
)

var ErrLastAdministrator = errors.New("cannot remove the last active site administrator")

// Serialize role and account lifecycle changes on both databases. This row
// already exists on every instance and is also used during site setup.
func lockAccountChanges(ctx context.Context, tx *sql.Tx) error {
	_, err := tx.ExecContext(ctx, `UPDATE site_settings SET id = id WHERE id = 1`)
	return err
}

// Acquire before repository or user locks when their order can conflict with
// account lifecycle changes. SQLite serializes these writes by itself.
func (s *Store) lockAccountLifecycleShared(ctx context.Context, tx *sql.Tx) error {
	if !s.isPostgres() {
		return nil
	}
	_, err := tx.ExecContext(ctx, `SELECT id FROM site_settings WHERE id = 1 FOR SHARE`)
	return err
}

type accountRemovalState struct {
	admin     int
	deletedAt string
}

func loadRemovableAccount(ctx context.Context, tx *sql.Tx, id int64) (accountRemovalState, error) {
	var state accountRemovalState
	err := tx.QueryRowContext(ctx, `SELECT is_admin, deleted_at FROM users WHERE id = ? AND retired_at = ''`, id).
		Scan(&state.admin, &state.deletedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return state, ErrNotFound
	}
	if err != nil || state.admin == 0 || state.deletedAt != "" {
		return state, err
	}
	var another bool
	err = tx.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM users WHERE id <> ? AND is_admin = 1 AND deleted_at = '')`, id).
		Scan(&another)
	if err == nil && !another {
		return state, ErrLastAdministrator
	}
	return state, err
}

// RetireAccount closes the account permanently while keeping the identity row
// for author attribution and the existing repository namespace reservation.
func (s *Store) RetireAccount(ctx context.Context, id int64) error {
	return s.retireAccount(ctx, id, "")
}

func (s *Store) retireAccount(ctx context.Context, id int64, cutoff string) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := lockAccountChanges(ctx, tx); err != nil {
		return err
	}
	state, err := loadRemovableAccount(ctx, tx, id)
	if err != nil {
		return err
	}
	if cutoff != "" && (state.deletedAt == "" || state.deletedAt >= cutoff) {
		return ErrNotFound
	}
	now := nowUTC()
	if _, err := tx.ExecContext(ctx, `UPDATE users
		SET retired_at = ?, deleted_at = CASE WHEN deleted_at = '' THEN ? ELSE deleted_at END,
		    email = ?, password_hash = '', is_admin = 0, auth_source = 'local',
		    totp_secret = '', totp_enabled = 0, quota_bytes = 0,
		    last_login_at = NULL, email_verified_at = NULL, updated_at = ?
		WHERE id = ?`, now, now, "retired:"+rand.Text(), now, id); err != nil {
		return err
	}
	if err := revokeAccountCredentials(ctx, tx, id); err != nil {
		return err
	}
	for _, q := range []string{
		`DELETE FROM ssh_keys WHERE user_id = ?`,
		`DELETE FROM identities WHERE user_id = ?`,
		`DELETE FROM sso_subject_owners WHERE user_id = ?`,
		`DELETE FROM totp_recovery_codes WHERE user_id = ?`,
		`DELETE FROM user_passkeys WHERE user_id = ?`,
		`DELETE FROM passkey_user_handles WHERE user_id = ?`,
		`DELETE FROM notif_prefs WHERE user_id = ?`,
		`DELETE FROM org_members WHERE user_id = ?`,
		`DELETE FROM repo_collaborators WHERE user_id = ?`,
		`DELETE FROM entity_index WHERE kind = 'user' AND id = ?`,
	} {
		if _, err := tx.ExecContext(ctx, q, id); err != nil {
			return err
		}
	}
	if err := trashPersonalAssets(ctx, tx, id, now); err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM repo_push_mirrors WHERE repo_id IN
		(SELECT id FROM repos WHERE owner_id = ? AND org_id IS NULL)`, id); err != nil {
		return err
	}
	return tx.Commit()
}

func revokeAccountCredentials(ctx context.Context, tx *sql.Tx, id int64) error {
	for _, q := range []string{
		`DELETE FROM sessions WHERE user_id = ?`,
		`DELETE FROM tokens WHERE user_id = ?`,
		`DELETE FROM registry_tokens WHERE user_id = ?`,
		`DELETE FROM password_resets WHERE user_id = ?`,
		`DELETE FROM email_verifications WHERE user_id = ?`,
		`DELETE FROM auth_challenges WHERE user_id = ?`,
	} {
		if _, err := tx.ExecContext(ctx, q, id); err != nil {
			return err
		}
	}
	return nil
}

func trashPersonalAssets(ctx context.Context, tx *sql.Tx, id int64, at string) error {
	if _, err := tx.ExecContext(ctx, `UPDATE repos SET deleted_at = ? WHERE owner_id = ? AND org_id IS NULL AND deleted_at = ''`, at, id); err != nil {
		return err
	}
	_, err := tx.ExecContext(ctx, `UPDATE packages SET deleted_at = ? WHERE owner_id = ? AND deleted_at = ''`, at, id)
	return err
}
