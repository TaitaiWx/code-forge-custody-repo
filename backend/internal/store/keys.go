package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"

	"golang.org/x/crypto/ssh"
)

type SSHKey struct {
	ID          int64
	UserID      int64
	Title       string
	Fingerprint string
	PublicKey   string
	CreatedAt   time.Time
	LastUsedAt  *time.Time
}

func (s *Store) AddSSHKey(ctx context.Context, userID int64, title, publicKey string) (int64, error) {
	publicKey = strings.TrimSpace(publicKey)
	if title == "" || publicKey == "" {
		return 0, fmt.Errorf("title and public_key required")
	}
	pk, _, _, _, err := ssh.ParseAuthorizedKey([]byte(publicKey))
	if err != nil {
		return 0, fmt.Errorf("invalid public key: %w", err)
	}
	fp := ssh.FingerprintSHA256(pk)
	now := nowUTC()
	id, err := insertID(ctx, s.db,
		`INSERT INTO ssh_keys (user_id, title, fingerprint, public_key, created_at) VALUES (?, ?, ?, ?, ?)`,
		userID, title, fp, publicKey, now)
	if err != nil {
		return 0, fmt.Errorf("insert key: %w", err)
	}
	return id, nil
}

func (s *Store) DeleteSSHKey(ctx context.Context, userID, keyID int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM ssh_keys WHERE id = ? AND user_id = ?`, keyID, userID)
	if err != nil {
		return err
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) ListSSHKeysForUser(ctx context.Context, userID int64) ([]*SSHKey, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, user_id, title, fingerprint, public_key, created_at, last_used_at
		 FROM ssh_keys WHERE user_id = ? ORDER BY created_at DESC`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*SSHKey{}
	for rows.Next() {
		k, err := scanSSHKey(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, k)
	}
	return out, rows.Err()
}

// FindUserByFingerprint looks up the user who owns the given SSH key fingerprint.
// Returns ErrNotFound if no key matches.
func (s *Store) FindUserByFingerprint(ctx context.Context, fingerprint string) (*User, *SSHKey, error) {
	row := s.db.QueryRowContext(ctx, `
		SELECT k.id, k.user_id, k.title, k.fingerprint, k.public_key, k.created_at, k.last_used_at
		FROM ssh_keys k WHERE k.fingerprint = ?`, fingerprint)
	k, err := scanSSHKey(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil, ErrNotFound
	}
	if err != nil {
		return nil, nil, err
	}
	// A trashed user's keys stay on file (restore brings them back) but
	// must not authenticate in the meantime.
	u, err := s.GetActiveUserByID(ctx, k.UserID)
	if err != nil {
		return nil, nil, err
	}
	go func() {
		_, _ = s.db.ExecContext(context.Background(),
			`UPDATE ssh_keys SET last_used_at = ? WHERE id = ?`, nowUTC(), k.ID)
	}()
	return u, k, nil
}

func scanSSHKey(rs rowScanner) (*SSHKey, error) {
	var k SSHKey
	var created string
	var lastUsed sql.NullString
	if err := rs.Scan(&k.ID, &k.UserID, &k.Title, &k.Fingerprint, &k.PublicKey, &created, &lastUsed); err != nil {
		return nil, err
	}
	k.CreatedAt = parseTime(created)
	if lastUsed.Valid {
		t := parseTime(lastUsed.String)
		k.LastUsedAt = &t
	}
	return &k, nil
}
