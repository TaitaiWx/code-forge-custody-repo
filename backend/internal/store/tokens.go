package store

import (
	"context"
	"crypto/rand"
	"crypto/sha256"
	"database/sql"
	"encoding/base64"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"
	"time"
)

// TokenPrefix is shown to users so they can recognize/revoke tokens easily.
const TokenPrefix = "forged_pat_"

type Token struct {
	ID         int64
	UserID     int64
	Name       string
	Scopes     string
	CreatedAt  time.Time
	LastUsedAt *time.Time
}

// CreateToken generates a fresh PAT, stores its sha256 hash, and returns the
// plaintext exactly once for the user to copy.
func (s *Store) CreateToken(ctx context.Context, userID int64, name, scopes string) (plaintext string, t *Token, err error) {
	if name == "" {
		return "", nil, fmt.Errorf("name required")
	}
	if scopes == "" {
		scopes = "repo"
	}
	raw := make([]byte, 24)
	if _, err := rand.Read(raw); err != nil {
		return "", nil, err
	}
	plaintext = TokenPrefix + base64.RawURLEncoding.EncodeToString(raw)
	hash := hashToken(plaintext)
	now := nowUTC()
	id, err := insertID(ctx, s.db,
		`INSERT INTO tokens (user_id, name, token_hash, scopes, created_at) VALUES (?, ?, ?, ?, ?)`,
		userID, name, hash, scopes, now)
	if err != nil {
		return "", nil, fmt.Errorf("insert token: %w", err)
	}
	created, _ := time.Parse(time.RFC3339Nano, now)
	return plaintext, &Token{ID: id, UserID: userID, Name: name, Scopes: scopes, CreatedAt: created}, nil
}

func (s *Store) ListTokens(ctx context.Context, userID int64) ([]*Token, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, user_id, name, scopes, created_at, last_used_at
		 FROM tokens WHERE user_id = ? ORDER BY created_at DESC`, userID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Token{}
	for rows.Next() {
		t, err := scanToken(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, t)
	}
	return out, rows.Err()
}

func (s *Store) DeleteToken(ctx context.Context, userID, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM tokens WHERE id = ? AND user_id = ?`, id, userID)
	if err != nil {
		return err
	}
	n, _ := res.RowsAffected()
	if n == 0 {
		return ErrNotFound
	}
	return nil
}

// FindUserByToken looks up the user owning the given plaintext token.
func (s *Store) FindUserByToken(ctx context.Context, plaintext string) (*User, error) {
	if !strings.HasPrefix(plaintext, TokenPrefix) {
		return nil, ErrNotFound
	}
	hash := hashToken(plaintext)
	row := s.db.QueryRowContext(ctx,
		`SELECT t.user_id FROM tokens t JOIN users u ON u.id = t.user_id
		 WHERE t.token_hash = ? AND u.deleted_at = ''`, hash)
	var uid int64
	if err := row.Scan(&uid); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	go func() {
		_, _ = s.db.ExecContext(context.Background(),
			`UPDATE tokens SET last_used_at = ? WHERE token_hash = ?`, nowUTC(), hash)
	}()
	return s.GetActiveUserByID(ctx, uid)
}

func hashToken(plaintext string) string {
	h := sha256.Sum256([]byte(plaintext))
	return hex.EncodeToString(h[:])
}

func scanToken(rs rowScanner) (*Token, error) {
	var t Token
	var created string
	var lastUsed sql.NullString
	if err := rs.Scan(&t.ID, &t.UserID, &t.Name, &t.Scopes, &created, &lastUsed); err != nil {
		return nil, err
	}
	t.CreatedAt = parseTime(created)
	if lastUsed.Valid {
		ts := parseTime(lastUsed.String)
		t.LastUsedAt = &ts
	}
	return &t, nil
}
