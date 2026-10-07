package store

import (
	"context"
	"crypto/aes"
	"crypto/cipher"
	"crypto/rand"
	"crypto/sha256"
	"encoding/base64"
	"errors"
	"fmt"
	"io"
	"time"
)

// CISecret stores an encrypted-at-rest CI secret. Decryption requires the
// key passed to DecryptSecret (derived from the forged internal token).
type CISecret struct {
	ID        int64
	RepoID    int64
	Name      string
	CreatedAt time.Time
	UpdatedAt time.Time
}

// DeriveSecretKey returns a stable 32-byte AEAD key from the forged internal
// token. Rotating the internal token invalidates all secrets (callers must
// re-set them) — this is acceptable for an MVP.
func DeriveSecretKey(internalToken string) []byte {
	h := sha256.Sum256([]byte("forged-ci-secret-v1\x00" + internalToken))
	return h[:]
}

// EncryptSecret seals plaintext with AES-GCM and returns base64(nonce || ciphertext).
func EncryptSecret(key []byte, plaintext string) (string, error) {
	if len(key) != 32 {
		return "", errors.New("key must be 32 bytes")
	}
	block, err := aes.NewCipher(key)
	if err != nil {
		return "", err
	}
	gcm, err := cipher.NewGCM(block)
	if err != nil {
		return "", err
	}
	nonce := make([]byte, gcm.NonceSize())
	if _, err := io.ReadFull(rand.Reader, nonce); err != nil {
		return "", err
	}
	sealed := gcm.Seal(nonce, nonce, []byte(plaintext), nil)
	return base64.StdEncoding.EncodeToString(sealed), nil
}

// DecryptSecret reverses EncryptSecret.
func DecryptSecret(key []byte, encoded string) (string, error) {
	if len(key) != 32 {
		return "", errors.New("key must be 32 bytes")
	}
	raw, err := base64.StdEncoding.DecodeString(encoded)
	if err != nil {
		return "", fmt.Errorf("base64: %w", err)
	}
	block, _ := aes.NewCipher(key)
	gcm, _ := cipher.NewGCM(block)
	if len(raw) < gcm.NonceSize() {
		return "", errors.New("ciphertext too short")
	}
	nonce, ct := raw[:gcm.NonceSize()], raw[gcm.NonceSize():]
	pt, err := gcm.Open(nil, nonce, ct, nil)
	if err != nil {
		return "", fmt.Errorf("decrypt: %w", err)
	}
	return string(pt), nil
}

func (s *Store) PutSecret(ctx context.Context, repoID int64, name, encrypted string) (int64, error) {
	now := nowUTC()
	res, err := s.db.ExecContext(ctx, `
		INSERT INTO ci_secrets (repo_id, name, encrypted, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?)
		ON CONFLICT(repo_id, name) DO UPDATE SET encrypted = excluded.encrypted, updated_at = excluded.updated_at`,
		repoID, name, encrypted, now, now)
	if err != nil {
		return 0, err
	}
	return res.LastInsertId()
}

func (s *Store) ListSecrets(ctx context.Context, repoID int64) ([]*CISecret, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, repo_id, name, created_at, updated_at FROM ci_secrets WHERE repo_id = ? ORDER BY name`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*CISecret
	for rows.Next() {
		var c CISecret
		var created, updated string
		if err := rows.Scan(&c.ID, &c.RepoID, &c.Name, &created, &updated); err != nil {
			return nil, err
		}
		c.CreatedAt = parseTime(created)
		c.UpdatedAt = parseTime(updated)
		out = append(out, &c)
	}
	return out, rows.Err()
}

func (s *Store) DeleteSecret(ctx context.Context, repoID int64, name string) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM ci_secrets WHERE repo_id = ? AND name = ?`, repoID, name)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// SecretValues returns all decrypted secrets for the repo as a map name->plaintext.
// Used by the CI engine when materializing the workflow environment.
func (s *Store) SecretValues(ctx context.Context, repoID int64, key []byte) (map[string]string, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT name, encrypted FROM ci_secrets WHERE repo_id = ?`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := map[string]string{}
	for rows.Next() {
		var name, enc string
		if err := rows.Scan(&name, &enc); err != nil {
			return nil, err
		}
		v, err := DecryptSecret(key, enc)
		if err != nil {
			continue
		}
		out[name] = v
	}
	return out, rows.Err()
}
