package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/base64"
	"errors"
)

var ErrPasskeyLimit = errors.New("an account can have at most 10 passkeys")
var ErrPasskeyExists = errors.New("this passkey is already registered")
var ErrCredentialVerificationChanged = errors.New("sign in and verify your current credentials again")

func CredentialVerificationDigest(passwordHash, totpSecret string, totpEnabled bool) string {
	if totpEnabled {
		return AuthChallengeKey("totp\x00" + passwordHash + "\x00" + totpSecret)
	}
	return AuthChallengeKey("password\x00" + passwordHash)
}

type Passkey struct {
	ID           int64  `json:"id"`
	Name         string `json:"name"`
	RPID         string `json:"rp_id"`
	CreatedAt    string `json:"created_at"`
	LastUsedAt   string `json:"last_used_at,omitempty"`
	UserID       int64  `json:"-"`
	CredentialID string `json:"-"`
	Credential   string `json:"-"`
	Revision     int64  `json:"-"`
}

func (s *Store) EnsurePasskeyHandle(ctx context.Context, userID int64) ([]byte, error) {
	handle := make([]byte, 32)
	if _, err := rand.Read(handle); err != nil {
		return nil, err
	}
	_, err := s.db.ExecContext(ctx, `INSERT INTO passkey_user_handles(user_id, handle) VALUES (?, ?)
		ON CONFLICT(user_id) DO NOTHING`, userID, base64.RawURLEncoding.EncodeToString(handle))
	if err != nil {
		return nil, err
	}
	return s.PasskeyHandle(ctx, userID)
}

func (s *Store) PasskeyHandle(ctx context.Context, userID int64) ([]byte, error) {
	var handle string
	err := s.db.QueryRowContext(ctx, `SELECT handle FROM passkey_user_handles WHERE user_id = ?`, userID).Scan(&handle)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	return base64.RawURLEncoding.DecodeString(handle)
}

const passkeyColumns = `id, name, rp_id, created_at, last_used_at, user_id, credential_id, credential, revision`

func scanPasskey(row rowScanner) (Passkey, error) {
	var key Passkey
	err := row.Scan(&key.ID, &key.Name, &key.RPID, &key.CreatedAt, &key.LastUsedAt,
		&key.UserID, &key.CredentialID, &key.Credential, &key.Revision)
	if errors.Is(err, sql.ErrNoRows) {
		return key, ErrNotFound
	}
	return key, err
}

func (s *Store) ListPasskeys(ctx context.Context, userID int64) ([]Passkey, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT `+passkeyColumns+` FROM user_passkeys WHERE user_id = ? ORDER BY id`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	keys := []Passkey{}
	for rows.Next() {
		key, err := scanPasskey(rows)
		if err != nil {
			return nil, err
		}
		keys = append(keys, key)
	}
	return keys, rows.Err()
}

func (s *Store) PasskeyByCredential(ctx context.Context, rpID, credentialID string) (Passkey, error) {
	return scanPasskey(s.db.QueryRowContext(ctx, `SELECT `+passkeyColumns+` FROM user_passkeys WHERE rp_id = ? AND credential_id = ?`, rpID, credentialID))
}

func (s *Store) CreatePasskey(ctx context.Context, key Passkey, sessionToken, verification string) (Passkey, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return Passkey{}, err
	}
	defer tx.Rollback()
	if err := s.lockCredentialManagement(ctx, tx, key.UserID, sessionToken, verification); err != nil {
		return Passkey{}, err
	}
	var count int
	if err := tx.QueryRowContext(ctx, `SELECT COUNT(*) FROM user_passkeys WHERE user_id = ?`, key.UserID).Scan(&count); err != nil {
		return Passkey{}, err
	}
	if count >= 10 {
		return Passkey{}, ErrPasskeyLimit
	}
	key.CreatedAt = nowUTC()
	key.ID, err = insertID(ctx, tx, `INSERT INTO user_passkeys(user_id, rp_id, credential_id, name, credential, created_at)
		VALUES (?, ?, ?, ?, ?, ?) ON CONFLICT(rp_id, credential_id) DO NOTHING`,
		key.UserID, key.RPID, key.CredentialID, key.Name, key.Credential, key.CreatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return Passkey{}, ErrPasskeyExists
	}
	if err != nil {
		return Passkey{}, err
	}
	return key, tx.Commit()
}

func (s *Store) RecordPasskeyUse(ctx context.Context, key Passkey, credential string) error {
	return checkCredentialRow(s.db.ExecContext(ctx, `UPDATE user_passkeys SET credential = ?, last_used_at = ?, revision = revision + 1
		WHERE id = ? AND revision = ? AND EXISTS (SELECT 1 FROM users WHERE id = ? AND deleted_at = '')`,
		credential, nowUTC(), key.ID, key.Revision, key.UserID))
}

func (s *Store) DeletePasskey(ctx context.Context, userID, id int64, sessionToken, verification string) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := s.lockCredentialManagement(ctx, tx, userID, sessionToken, verification); err != nil {
		return err
	}
	if err := checkCredentialRow(tx.ExecContext(ctx, `DELETE FROM user_passkeys WHERE id = ? AND user_id = ?`, id, userID)); err != nil {
		return err
	}
	return tx.Commit()
}

func (s *Store) PasskeyActive(ctx context.Context, userID, passkeyID int64) (bool, error) {
	var active bool
	err := s.db.QueryRowContext(ctx, `SELECT EXISTS(SELECT 1 FROM user_passkeys p JOIN users u ON u.id = p.user_id
		WHERE p.user_id = ? AND p.id = ? AND u.deleted_at = '')`, userID, passkeyID).Scan(&active)
	return active, err
}

// RevokeUserPasskeys is the site recovery operation for a compromised device.
// Issue or revoke sessions under the same account row lock.
func (s *Store) RevokeUserPasskeys(ctx context.Context, userID int64) (int64, error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return 0, err
	}
	defer tx.Rollback()
	if err := checkCredentialRow(tx.ExecContext(ctx, `UPDATE users SET id = id WHERE id = ? AND deleted_at = ''`, userID)); err != nil {
		return 0, err
	}
	res, err := tx.ExecContext(ctx, `DELETE FROM user_passkeys WHERE user_id = ?`, userID)
	if err != nil {
		return 0, err
	}
	n, err := res.RowsAffected()
	if err != nil {
		return 0, err
	}
	for _, statement := range []string{
		`DELETE FROM auth_challenges WHERE user_id = ?`,
		`DELETE FROM sessions WHERE user_id = ?`,
	} {
		if _, err := tx.ExecContext(ctx, statement, userID); err != nil {
			return 0, err
		}
	}
	return n, tx.Commit()
}

func (s *Store) lockCredentialManagement(ctx context.Context, tx *sql.Tx, userID int64, sessionToken, verification string) error {
	// The user row lock also fences account retirement and factor changes.
	var passwordHash, secret string
	var totpEnabled int
	err := tx.QueryRowContext(ctx, `UPDATE users SET id = id WHERE id = ? AND deleted_at = ''
		RETURNING password_hash, totp_secret, totp_enabled`, userID).Scan(&passwordHash, &secret, &totpEnabled)
	if errors.Is(err, sql.ErrNoRows) || err == nil && CredentialVerificationDigest(passwordHash, secret, totpEnabled != 0) != verification {
		return ErrCredentialVerificationChanged
	}
	if err != nil {
		return err
	}
	query := `SELECT token FROM sessions WHERE token = ? AND user_id = ? AND expires_at > ?`
	if s.isPostgres() {
		query += ` FOR SHARE`
	}
	var token string
	err = tx.QueryRowContext(ctx, query, sessionToken, userID, nowUTC()).Scan(&token)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrCredentialVerificationChanged
	}
	return err
}

func checkCredentialRow(res sql.Result, err error) error {
	if err != nil {
		return err
	}
	n, err := res.RowsAffected()
	if err == nil && n == 0 {
		return ErrNotFound
	}
	return err
}
