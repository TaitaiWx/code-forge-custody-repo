package store

import (
	"context"
	"database/sql"
	"errors"
)

type SecretProtectionMode string

const (
	SecretProtectionDisabled SecretProtectionMode = "disabled"
	SecretProtectionMonitor  SecretProtectionMode = "monitor"
	SecretProtectionBlock    SecretProtectionMode = "block"
)

var ErrSecretProtectionMode = errors.New("mode must be disabled, monitor, or block")

type SecretProtectionPolicy struct {
	Mode             SecretProtectionMode `json:"mode"`
	InheritedMinimum SecretProtectionMode `json:"inherited_minimum"`
	EffectiveMode    SecretProtectionMode `json:"effective_mode"`
}

// The anchor is the immediate parent group. UNION terminates even if old data
// contains a cycle. Read from the writer so policy edits reach every replica.
const inheritedSecretProtection = `
	), ancestors(id, parent_id, mode) AS (
		SELECT o.id, o.parent_id, o.secret_protection_mode FROM orgs o JOIN target t ON o.id = t.parent_id
		UNION
		SELECT o.id, o.parent_id, o.secret_protection_mode FROM orgs o JOIN ancestors a ON o.id = a.parent_id
	)
	SELECT target.mode, COALESCE((SELECT mode FROM ancestors
		ORDER BY CASE mode WHEN 'block' THEN 2 WHEN 'monitor' THEN 1 ELSE 0 END DESC LIMIT 1), 'disabled')
	FROM target`

func (s *Store) RepoSecretProtection(ctx context.Context, repoID int64) (SecretProtectionMode, error) {
	policy, err := s.RepoSecretProtectionPolicy(ctx, repoID)
	return policy.EffectiveMode, err
}

func (s *Store) RepoSecretProtectionPolicy(ctx context.Context, repoID int64) (SecretProtectionPolicy, error) {
	row := s.db.QueryRowContext(ctx, `
		WITH RECURSIVE target(parent_id, mode) AS (
			SELECT r.org_id, COALESCE(p.mode, 'disabled')
			FROM repos r LEFT JOIN repo_secret_protection p ON p.repo_id = r.id WHERE r.id = ?
	`+inheritedSecretProtection, repoID)
	return scanSecretProtectionPolicy(row)
}

func (s *Store) GroupSecretProtectionPolicy(ctx context.Context, orgID int64) (SecretProtectionPolicy, error) {
	row := s.db.QueryRowContext(ctx, `
		WITH RECURSIVE target(parent_id, mode) AS (
			SELECT parent_id, secret_protection_mode FROM orgs WHERE id = ?
	`+inheritedSecretProtection, orgID)
	return scanSecretProtectionPolicy(row)
}

func scanSecretProtectionPolicy(row *sql.Row) (SecretProtectionPolicy, error) {
	var policy SecretProtectionPolicy
	err := row.Scan(&policy.Mode, &policy.InheritedMinimum)
	if errors.Is(err, sql.ErrNoRows) {
		return policy, ErrNotFound
	}
	policy.EffectiveMode = policy.Mode
	if policy.InheritedMinimum == SecretProtectionBlock || policy.Mode == SecretProtectionDisabled {
		policy.EffectiveMode = policy.InheritedMinimum
	}
	return policy, err
}

func (s *Store) SetGroupSecretProtection(ctx context.Context, orgID int64, mode SecretProtectionMode) error {
	switch mode {
	case SecretProtectionDisabled, SecretProtectionMonitor, SecretProtectionBlock:
		_, err := s.db.ExecContext(ctx, "UPDATE orgs SET secret_protection_mode = ? WHERE id = ?", mode, orgID)
		return err
	default:
		return ErrSecretProtectionMode
	}
}

func (s *Store) SetRepoSecretProtection(ctx context.Context, repoID int64, mode SecretProtectionMode) error {
	switch mode {
	case SecretProtectionDisabled:
		_, err := s.db.ExecContext(ctx, "DELETE FROM repo_secret_protection WHERE repo_id = ?", repoID)
		return err
	case SecretProtectionMonitor, SecretProtectionBlock:
		_, err := s.db.ExecContext(ctx, `INSERT INTO repo_secret_protection (repo_id, mode) VALUES (?, ?)
			ON CONFLICT(repo_id) DO UPDATE SET mode = excluded.mode`, repoID, mode)
		return err
	default:
		return ErrSecretProtectionMode
	}
}
