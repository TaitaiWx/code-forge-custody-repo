package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"errors"
	"time"
)

const sessionTTL = 30 * 24 * time.Hour // 30 days

type Session struct {
	Token      string
	UserID     int64
	CreatedAt  time.Time
	ExpiresAt  time.Time
	LastSeenAt time.Time
	IP         string
	UserAgent  string
}

func (s *Store) CreateSession(ctx context.Context, userID int64, ip, ua string) (*Session, error) {
	return s.CreateSSOSession(ctx, userID, ip, ua, nil)
}

// CreateSSOSession only issues a session if a managed provider still has the
// configuration that validated this login. Static providers pass nil.
func (s *Store) CreateSSOSession(ctx context.Context, userID int64, ip, ua string, version *SSOProviderVersion) (*Session, error) {
	if version == nil {
		return s.createSession(ctx, userID, ip, ua, "", nil, nil)
	}
	guard, args := s.ssoProviderGuard(version)
	return s.createSession(ctx, userID, ip, ua, "WHERE "+guard, args, ErrSSOProviderChanged)
}

func (s *Store) ssoProviderGuard(version *SSOProviderVersion) (string, []any) {
	guard := `EXISTS (SELECT 1 FROM sso_providers WHERE ` + ssoProviderVersionFilter
	if s.isPostgres() {
		guard += ` FOR SHARE`
	}
	return guard + ")", []any{version.ID, version.Revision, version.UpdatedAt}
}

func (s *Store) CreateSSOIdentitySession(ctx context.Context, identity SSOIdentity, ip, ua string, version *SSOProviderVersion) (*Session, error) {
	// Hold share locks through insertion so account disablement and unlink
	// either precede issuance or revoke the session afterward.
	guard := `WHERE EXISTS (SELECT 1 FROM users u JOIN identities i ON i.user_id = u.id
		WHERE u.id = ? AND i.id = ? AND i.issuer = ? AND i.revoked_at = '' AND u.deleted_at = ''`
	if s.isPostgres() {
		guard += ` FOR SHARE OF u, i`
	}
	guard += ")"
	args := []any{identity.UserID, identity.ID, identity.Issuer}
	if version != nil {
		providerGuard, providerArgs := s.ssoProviderGuard(version)
		guard += " AND " + providerGuard
		args = append(args, providerArgs...)
	}
	session, err := s.createSession(ctx, identity.UserID, ip, ua, guard, args, ErrExternalIdentityUnavailable)
	if errors.Is(err, ErrExternalIdentityUnavailable) && version != nil {
		if err := s.CheckSSOProviderVersion(ctx, *version); err != nil {
			return nil, err
		}
	}
	return session, err
}

// CreatePasskeySession fences account and credential revocation and rechecks
// policy at issuance. An account with enabled TOTP must match the verified
// factor, including its secret, at the time the session is inserted.
func (s *Store) CreatePasskeySession(ctx context.Context, userID, passkeyID int64, ip, ua, totpSecret string) (*Session, error) {
	guard := `WHERE EXISTS (SELECT 1 FROM users u JOIN user_passkeys p ON p.user_id = u.id
		WHERE u.id = ? AND p.id = ? AND u.deleted_at = ''
		AND ((u.totp_enabled = 0 AND ? = '' AND NOT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND require_2fa_global = 1))
			OR (u.totp_enabled = 1 AND ? <> '' AND u.totp_secret = ?))
		AND NOT EXISTS (SELECT 1 FROM org_members m JOIN orgs o ON o.id = m.org_id
			WHERE m.user_id = u.id AND (o.require_sso = 1 OR (o.require_2fa = 1 AND u.totp_enabled = 0)))`
	if s.isPostgres() {
		guard += ` FOR SHARE OF u, p`
	}
	return s.createSession(ctx, userID, ip, ua, guard+")",
		[]any{userID, passkeyID, totpSecret, totpSecret, totpSecret}, ErrNotFound)
}

// CreatePasswordSession checks that the verified password and factor are
// still current when a mixed Go/Rust installation issues a browser session.
func (s *Store) CreatePasswordSession(ctx context.Context, userID int64, passwordHash, ip, ua, totpSecret string) (*Session, error) {
	guard := `WHERE EXISTS (SELECT 1 FROM users u WHERE u.id = ?
		AND u.deleted_at = '' AND u.retired_at = '' AND u.password_hash = ?
		AND ((u.totp_enabled = 0 AND ? = '')
			OR (u.totp_enabled <> 0 AND ? <> '' AND u.totp_secret = ?))`
	if s.isPostgres() {
		guard += ` FOR SHARE OF u`
	}
	return s.createSession(ctx, userID, ip, ua, guard+")",
		[]any{userID, passwordHash, totpSecret, totpSecret, totpSecret}, ErrNotFound)
}

func (s *Store) createSession(ctx context.Context, userID int64, ip, ua, guard string, guardArgs []any, rejected error) (*Session, error) {
	tokBytes := make([]byte, 32)
	if _, err := rand.Read(tokBytes); err != nil {
		return nil, err
	}
	tok := hex.EncodeToString(tokBytes)
	now := time.Now().UTC()
	exp := now.Add(sessionTTL)
	query := `INSERT INTO sessions (token, user_id, created_at, expires_at, last_seen_at, ip, user_agent)`
	args := []any{tok, userID, now.Format(time.RFC3339Nano), exp.Format(time.RFC3339Nano), now.Format(time.RFC3339Nano), ip, ua}
	if guard == "" {
		query += ` VALUES (?, ?, ?, ?, ?, ?, ?)`
	} else {
		query += ` SELECT ?, ?, ?, ?, ?, ?, ? ` + guard
		args = append(args, guardArgs...)
	}
	result, err := s.db.ExecContext(ctx, query, args...)
	if err != nil {
		return nil, err
	}
	if rejected != nil {
		count, err := result.RowsAffected()
		if err != nil {
			return nil, err
		}
		if count == 0 {
			return nil, rejected
		}
	}
	return &Session{Token: tok, UserID: userID, CreatedAt: now, ExpiresAt: exp, LastSeenAt: now, IP: ip, UserAgent: ua}, nil
}

// GetSession resolves a session token. Sessions of soft-deleted users are
// treated as nonexistent (SoftDeleteUser also purges them outright).
func (s *Store) GetSession(ctx context.Context, token string) (*Session, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT s.token, s.user_id, s.created_at, s.expires_at, COALESCE(s.last_seen_at, ''), COALESCE(s.ip, ''), COALESCE(s.user_agent, '')
		 FROM sessions s JOIN users u ON u.id = s.user_id
		 WHERE s.token = ? AND u.deleted_at = ''`, token)
	var sess Session
	var created, expires, lastSeen string
	err := row.Scan(&sess.Token, &sess.UserID, &created, &expires, &lastSeen, &sess.IP, &sess.UserAgent)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	sess.CreatedAt = parseTime(created)
	sess.ExpiresAt = parseTime(expires)
	sess.LastSeenAt = parseTime(lastSeen)
	if time.Now().UTC().After(sess.ExpiresAt) {
		_ = s.DeleteSession(ctx, token)
		return nil, ErrNotFound
	}
	return &sess, nil
}

// TouchSession updates last_seen_at — called from auth middleware.
// Best-effort; errors are silent.
func (s *Store) TouchSession(ctx context.Context, token string) {
	_, _ = s.db.ExecContext(ctx,
		`UPDATE sessions SET last_seen_at = ? WHERE token = ?`,
		time.Now().UTC().Format(time.RFC3339Nano), token)
}

func (s *Store) DeleteSession(ctx context.Context, token string) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM sessions WHERE token = ?`, token)
	return err
}

func (s *Store) PurgeExpiredSessions(ctx context.Context) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM sessions WHERE expires_at < ?`,
		time.Now().UTC().Format(time.RFC3339Nano))
	return err
}

// ListSessionsForUser returns all active sessions belonging to userID, newest first.
func (s *Store) ListSessionsForUser(ctx context.Context, userID int64) ([]*Session, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT token, user_id, created_at, expires_at, COALESCE(last_seen_at, ''), COALESCE(ip, ''), COALESCE(user_agent, '')
		 FROM sessions WHERE user_id = ? AND expires_at > ?
		 ORDER BY COALESCE(last_seen_at, created_at) DESC`,
		userID, time.Now().UTC().Format(time.RFC3339Nano))
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Session{}
	for rows.Next() {
		var sess Session
		var created, expires, lastSeen string
		if err := rows.Scan(&sess.Token, &sess.UserID, &created, &expires, &lastSeen, &sess.IP, &sess.UserAgent); err != nil {
			return nil, err
		}
		sess.CreatedAt = parseTime(created)
		sess.ExpiresAt = parseTime(expires)
		sess.LastSeenAt = parseTime(lastSeen)
		out = append(out, &sess)
	}
	return out, rows.Err()
}

// DeleteUserSessionsExcept revokes every session for userID *except* the
// `exceptToken` one (typically the current session that issued the request).
// Used by "log out everywhere else" and after password change.
func (s *Store) DeleteUserSessionsExcept(ctx context.Context, userID int64, exceptToken string) (int64, error) {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM sessions WHERE user_id = ? AND token != ?`, userID, exceptToken)
	if err != nil {
		return 0, err
	}
	n, _ := res.RowsAffected()
	return n, nil
}
