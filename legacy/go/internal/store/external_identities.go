package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"strings"
)

// Identity links a forged user to an external identity provider (OIDC, LDAP).
// One user can have many identities (e.g. LDAP + OIDC + local).
type Identity struct {
	ID       int64
	UserID   int64
	Provider string // "oidc:keycloak" / "ldap" / "saml:..."
	Sub      string // provider's stable id
	Email    string
}

// FindUserByIdentity is the O(1) lookup at login time. Soft-deleted users
// are excluded (ErrNotFound) so a trashed account can't sign in via SSO.
func (s *Store) FindUserByIdentity(ctx context.Context, provider, sub string) (*User, error) {
	row := s.readDB().QueryRowContext(ctx,
		`SELECT u.id, u.username, u.email, u.password_hash, u.is_admin, u.created_at, COALESCE(u.updated_at, u.created_at)
		 FROM identities i JOIN users u ON u.id = i.user_id
		 WHERE i.provider = ? AND i.sub = ? AND i.revoked_at = '' AND u.deleted_at = ''`,
		provider, sub)
	var u User
	var created, updated string
	var isAdmin int
	err := row.Scan(&u.ID, &u.Username, &u.Email, &u.PasswordHash, &isAdmin, &created, &updated)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	u.IsAdmin = isAdmin != 0
	u.CreatedAt = parseTime(created)
	u.UpdatedAt = parseTime(updated)
	return &u, nil
}

// IdentityOwnerDeleted reports whether (provider, sub) is linked to a
// soft-deleted user. FindUserByIdentity hides such users; SSO login uses this
// to refuse the login instead of provisioning a replacement account.
func (s *Store) IdentityOwnerDeleted(ctx context.Context, provider, sub string) bool {
	var n int
	err := s.readDB().QueryRowContext(ctx,
		`SELECT COUNT(*) FROM identities i JOIN users u ON u.id = i.user_id
		 WHERE i.provider = ? AND i.sub = ? AND u.deleted_at <> ''`,
		provider, sub).Scan(&n)
	return err == nil && n > 0
}

// LinkIdentity attaches an external identity to an existing user.
// Idempotent: if (provider, sub) already exists, updates email and returns.
func (s *Store) LinkIdentity(ctx context.Context, userID int64, provider, sub, email string) error {
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO identities (user_id, provider, sub, email, created_at)
		 VALUES (?, ?, ?, ?, ?)
		 ON CONFLICT(provider, sub) DO UPDATE SET email = excluded.email`,
		userID, provider, sub, email, nowUTC())
	return err
}

// CreateExternalUser provisions a new account for an OIDC/LDAP login on first
// successful auth. Picks a random unused username if the preferred one is
// taken. Stores a random unguessable password hash so the local-password path
// can't be used to log in (must always come back through the external IdP).
func (s *Store) CreateExternalUser(ctx context.Context, preferredUsername, email, authSource string) (int64, string, error) {
	if email == "" {
		return 0, "", errors.New("email required")
	}
	username, err := pickAvailableUsername(ctx, s.db, preferredUsername, email)
	if err != nil {
		return 0, "", err
	}
	// Random unguessable password — cannot be used. Reset path is via the
	// external IdP, not /api/auth/forgot-password.
	rb := make([]byte, 32)
	if _, err := rand.Read(rb); err != nil {
		return 0, "", err
	}
	pw := hex.EncodeToString(rb)
	uid, err := s.CreateUser(ctx, username, email, pw, false)
	if err != nil {
		return 0, "", err
	}
	if _, err := s.db.ExecContext(ctx,
		`UPDATE users SET auth_source = ? WHERE id = ?`, authSource, uid); err != nil {
		return uid, username, err
	}
	return uid, username, nil
}

// pickAvailableUsername returns the preferred username if free, else
// preferred+suffix, else a derivation from the email local-part, else a hash.
func pickAvailableUsername(ctx context.Context, q queryRower, preferred, email string) (string, error) {
	isAvailable := func(name string) (bool, error) {
		var taken bool
		err := q.QueryRowContext(ctx, `SELECT EXISTS (
			SELECT 1 FROM users WHERE username = ? UNION ALL SELECT 1 FROM orgs WHERE name = ?
		)`, name, name).Scan(&taken)
		return !taken, err
	}
	candidates := []string{}
	if preferred != "" {
		candidates = append(candidates, sanitizeUsername(preferred))
	}
	if email != "" {
		if at := strings.IndexByte(email, '@'); at > 0 {
			candidates = append(candidates, sanitizeUsername(email[:at]))
		}
	}
	tried := map[string]bool{}
	for _, base := range candidates {
		if base == "" || tried[base] {
			continue
		}
		tried[base] = true
		available, err := isAvailable(base)
		if err != nil {
			return "", err
		}
		if available {
			return base, nil
		}
		// Try suffixes 2..99 before giving up.
		for n := 2; n < 100; n++ {
			cand := fmt.Sprintf("%s%d", base, n)
			available, err := isAvailable(cand)
			if err != nil {
				return "", err
			}
			if available {
				return cand, nil
			}
		}
	}
	// Fallback: random hex.
	rb := make([]byte, 4)
	_, _ = rand.Read(rb)
	return "user-" + hex.EncodeToString(rb), nil
}

// sanitizeUsername strips characters not allowed in a username.
func sanitizeUsername(s string) string {
	out := make([]byte, 0, len(s))
	for i := 0; i < len(s); i++ {
		c := s[i]
		switch {
		case c >= 'a' && c <= 'z', c >= 'A' && c <= 'Z', c >= '0' && c <= '9', c == '-', c == '_':
			out = append(out, c)
		case c == '.':
			out = append(out, '-')
		}
	}
	if len(out) == 0 {
		return ""
	}
	// Username must start with a letter.
	if !((out[0] >= 'a' && out[0] <= 'z') || (out[0] >= 'A' && out[0] <= 'Z')) {
		out = append([]byte("u"), out...)
	}
	if len(out) > 30 {
		out = out[:30]
	}
	return string(out)
}
