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
	tokBytes := make([]byte, 32)
	if _, err := rand.Read(tokBytes); err != nil {
		return nil, err
	}
	tok := hex.EncodeToString(tokBytes)
	now := time.Now().UTC()
	exp := now.Add(sessionTTL)
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO sessions (token, user_id, created_at, expires_at, last_seen_at, ip, user_agent) VALUES (?, ?, ?, ?, ?, ?, ?)`,
		tok, userID, now.Format(time.RFC3339Nano), exp.Format(time.RFC3339Nano),
		now.Format(time.RFC3339Nano), ip, ua)
	if err != nil {
		return nil, err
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
