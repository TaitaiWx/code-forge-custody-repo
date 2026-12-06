package store

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"time"
)

var (
	ErrSAMLRequestNotPending = errors.New("SAML InResponseTo does not match a pending AuthnRequest")
	ErrSAMLAssertionUsed     = errors.New("SAML assertion already used (replay)")
)

func samlStateKey(id string) string {
	sum := sha256.Sum256([]byte(id))
	return hex.EncodeToString(sum[:])
}

type SAMLRequestState struct {
	ReturnTo  string
	LinkToken string
}

func (s *Store) SaveSAMLRequest(ctx context.Context, provider, requestID string, state SAMLRequestState, expires time.Time) error {
	_, err := s.db.ExecContext(ctx, `INSERT INTO saml_login_state (provider, kind, state_id, expires_at, return_to, link_token)
		VALUES (?, 'request', ?, ?, ?, ?)`, provider, samlStateKey(requestID), expires.UnixMilli(), state.ReturnTo, state.LinkToken)
	return err
}

// ConsumeSAMLAssertion claims the assertion and consumes its pending request
// together. A rejected claim leaves the pending request available for a valid response.
func (s *Store) ConsumeSAMLAssertion(ctx context.Context, provider, assertionID, requestID string, now, expires time.Time) (SAMLRequestState, error) {
	var state SAMLRequestState
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return state, err
	}
	defer tx.Rollback()
	if requestID != "" {
		err = tx.QueryRowContext(ctx, `DELETE FROM saml_login_state
			WHERE provider = ? AND kind = 'request' AND state_id = ? AND expires_at > ?
			RETURNING return_to, link_token`, provider, samlStateKey(requestID), now.UnixMilli()).Scan(&state.ReturnTo, &state.LinkToken)
		if errors.Is(err, sql.ErrNoRows) {
			return state, ErrSAMLRequestNotPending
		}
		if err != nil {
			return state, err
		}
	}
	claimed, err := tx.ExecContext(ctx, `INSERT INTO saml_login_state (provider, kind, state_id, expires_at)
		VALUES (?, 'assertion', ?, ?)
		ON CONFLICT (provider, kind, state_id) DO NOTHING`, provider, samlStateKey(assertionID), expires.UnixMilli())
	if err != nil {
		return state, err
	}
	n, err := claimed.RowsAffected()
	if err != nil {
		return state, err
	}
	if n == 0 {
		return state, ErrSAMLAssertionUsed
	}
	if err := tx.Commit(); err != nil {
		return state, err
	}
	return state, nil
}

func (s *Store) PruneExpiredSAMLState(ctx context.Context, now time.Time) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM saml_login_state WHERE expires_at <= ?`, now.UnixMilli())
	return err
}
