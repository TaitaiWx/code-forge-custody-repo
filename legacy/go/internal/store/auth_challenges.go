package store

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"time"
)

// AuthChallengeKey hashes browser and session identifiers before storing them.
func AuthChallengeKey(value string) string {
	hash := sha256.Sum256([]byte(value))
	return hex.EncodeToString(hash[:])
}

// SaveAuthChallenge replaces an earlier challenge of the same kind for the
// same browser. An empty binding gives the new token its own slot.
func (s *Store) SaveAuthChallenge(ctx context.Context, kind, binding string, userID *int64, payload []byte, expires time.Time) (string, error) {
	token := rand.Text()
	hash := AuthChallengeKey(token)
	if binding == "" {
		binding = hash
	}
	_, err := s.db.ExecContext(ctx, `INSERT INTO auth_challenges(token_hash, kind, binding, user_id, payload, expires_at_ms)
		VALUES (?, ?, ?, ?, ?, ?)
		ON CONFLICT (kind, binding) DO UPDATE SET token_hash = excluded.token_hash, user_id = excluded.user_id,
			payload = excluded.payload, expires_at_ms = excluded.expires_at_ms`,
		hash, kind, binding, userID, string(payload), expires.UnixMilli())
	return token, err
}

// ConsumeAuthChallenge permits a single finish operation across all replicas.
// A mismatched browser cannot claim another browser's challenge.
func (s *Store) ConsumeAuthChallenge(ctx context.Context, kind, binding, token string, now time.Time) ([]byte, error) {
	hash := AuthChallengeKey(token)
	if binding == "" {
		binding = hash
	}
	var payload string
	err := s.db.QueryRowContext(ctx, `DELETE FROM auth_challenges
		WHERE token_hash = ? AND kind = ? AND binding = ? AND expires_at_ms > ?
		RETURNING payload`, hash, kind, binding, now.UnixMilli()).Scan(&payload)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return []byte(payload), err
}

func (s *Store) ReadAuthChallenge(ctx context.Context, kind, binding, token string, now time.Time) ([]byte, error) {
	var payload string
	err := s.db.QueryRowContext(ctx, `SELECT payload FROM auth_challenges
		WHERE token_hash = ? AND kind = ? AND binding = ? AND expires_at_ms > ?`,
		AuthChallengeKey(token), kind, binding, now.UnixMilli()).Scan(&payload)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return []byte(payload), err
}

func (s *Store) PruneExpiredAuthChallenges(ctx context.Context, now time.Time) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM auth_challenges WHERE expires_at_ms <= ?`, now.UnixMilli())
	return err
}
