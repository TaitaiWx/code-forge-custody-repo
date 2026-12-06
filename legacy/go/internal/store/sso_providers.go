package store

import (
	"context"
	"database/sql"
	"encoding/json"
	"errors"
	"fmt"
	"time"
)

// SSOProvider is one row in `sso_providers`.
//
// Config is the decoded per-kind config map. Callers receive plaintext values
// regardless of whether the row was stored encrypted; encryption is handled
// transparently by the Encrypt/Decrypt store helpers below.
type SSOProvider struct {
	ID          int64          `json:"id"`
	Kind        string         `json:"kind"` // "oidc" | "saml"
	Name        string         `json:"name"`
	DisplayName string         `json:"display_name"`
	Config      map[string]any `json:"config"`
	CreatedAt   time.Time      `json:"created_at"`
	UpdatedAt   time.Time      `json:"updated_at"`
}

// SSOProviderVersion identifies one committed configuration. UpdatedAt also
// detects writes by older binaries that don't update Revision during rollout.
type SSOProviderVersion struct {
	ID        int64
	Revision  string
	UpdatedAt string
}

type SSOProviderInfo struct {
	Kind, Name, DisplayName string
}

var ErrSSOProviderChanged = errors.New("SSO provider configuration changed")

const ssoProviderVersionFilter = `id = ? AND revision = ? AND updated_at = ?`

// CreateSSOProvider inserts (or replaces, by (kind,name) unique) a provider.
// If `key` is non-nil, the config blob is encrypted with AES-GCM; otherwise
// stored as plain JSON. The db column `is_encrypted` records which case.
func (s *Store) CreateSSOProvider(ctx context.Context, p SSOProvider, key []byte) (int64, error) {
	if p.Kind != "oidc" && p.Kind != "saml" {
		return 0, fmt.Errorf("kind must be 'oidc' or 'saml'")
	}
	if p.Name == "" {
		return 0, fmt.Errorf("name required")
	}
	raw, err := json.Marshal(p.Config)
	if err != nil {
		return 0, fmt.Errorf("encode config: %w", err)
	}
	blob := raw
	encrypted := 0
	if key != nil {
		ct, err := EncryptSecret(key, string(raw))
		if err != nil {
			return 0, fmt.Errorf("encrypt: %w", err)
		}
		blob = []byte(ct)
		encrypted = 1
	}
	now := nowUTC()
	revision, err := randomToken(16)
	if err != nil {
		return 0, err
	}
	id, err := insertID(ctx, s.db, `
		INSERT INTO sso_providers (kind, name, display_name, config_blob, is_encrypted, created_at, updated_at, revision)
		VALUES (?, ?, ?, ?, ?, ?, ?, ?)
		ON CONFLICT(kind, name) DO UPDATE SET
		    display_name = excluded.display_name,
		    config_blob = excluded.config_blob,
		    is_encrypted = excluded.is_encrypted,
		    updated_at = excluded.updated_at,
		    revision = excluded.revision`,
		p.Kind, p.Name, p.DisplayName, blob, encrypted, now, now, revision)
	if err != nil {
		return 0, err
	}
	return id, nil
}

func (s *Store) GetSSOProviderVersion(ctx context.Context, kind, name string) (SSOProviderVersion, error) {
	var version SSOProviderVersion
	err := s.readDB().QueryRowContext(ctx, `SELECT id, revision, updated_at FROM sso_providers WHERE kind = ? AND name = ?`,
		kind, name).Scan(&version.ID, &version.Revision, &version.UpdatedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return version, ErrNotFound
	}
	return version, err
}

func (s *Store) GetSSOProviderAtVersion(ctx context.Context, version SSOProviderVersion, key []byte) (*SSOProvider, error) {
	row := s.readDB().QueryRowContext(ctx, `
		SELECT id, kind, name, display_name, config_blob, is_encrypted, created_at, updated_at
		FROM sso_providers WHERE `+ssoProviderVersionFilter, version.ID, version.Revision, version.UpdatedAt)
	return scanSSOProviderRow(row, key)
}

func (s *Store) CheckSSOProviderVersion(ctx context.Context, version SSOProviderVersion) error {
	var id int64
	err := s.readDB().QueryRowContext(ctx, `SELECT id FROM sso_providers WHERE `+ssoProviderVersionFilter,
		version.ID, version.Revision, version.UpdatedAt).Scan(&id)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrSSOProviderChanged
	}
	return err
}

// ListSSOProviderInfo is safe for public login screens: it doesn't read or
// decrypt provider credentials.
func (s *Store) ListSSOProviderInfo(ctx context.Context, kind string) ([]SSOProviderInfo, error) {
	rows, err := s.readDB().QueryContext(ctx, `SELECT kind, name, display_name FROM sso_providers
		WHERE (kind = ? OR ? = '') ORDER BY kind, name`, kind, kind)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []SSOProviderInfo
	for rows.Next() {
		var info SSOProviderInfo
		if err := rows.Scan(&info.Kind, &info.Name, &info.DisplayName); err != nil {
			return nil, err
		}
		out = append(out, info)
	}
	return out, rows.Err()
}

func scanSSOProviderRow(row *sql.Row, key []byte) (*SSOProvider, error) {
	var p SSOProvider
	var blob []byte
	var encrypted int
	var created, updated string
	err := row.Scan(&p.ID, &p.Kind, &p.Name, &p.DisplayName, &blob, &encrypted, &created, &updated)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	plaintext := string(blob)
	if encrypted == 1 {
		if key == nil {
			return nil, fmt.Errorf("provider %s/%s is encrypted but no decryption key configured (set FORGED_SECRET_KEY)", p.Kind, p.Name)
		}
		pt, err := DecryptSecret(key, string(blob))
		if err != nil {
			return nil, fmt.Errorf("decrypt provider %s/%s: %w", p.Kind, p.Name, err)
		}
		plaintext = pt
	}
	if err := json.Unmarshal([]byte(plaintext), &p.Config); err != nil {
		return nil, fmt.Errorf("decode config: %w", err)
	}
	p.CreatedAt, _ = time.Parse(time.RFC3339Nano, created)
	p.UpdatedAt, _ = time.Parse(time.RFC3339Nano, updated)
	return &p, nil
}

func (s *Store) DeleteSSOProvider(ctx context.Context, kind, name string) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM sso_providers WHERE kind = ? AND name = ?`, kind, name)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}
