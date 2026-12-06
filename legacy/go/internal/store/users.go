package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"testing"
	"time"

	"golang.org/x/crypto/argon2"
)

var ErrNotFound = errors.New("not found")

type User struct {
	ID           int64
	Username     string
	Email        string
	PasswordHash string
	IsAdmin      bool
	CreatedAt    time.Time
	UpdatedAt    time.Time
	// Deleted is true when the account is trashed or permanently closed.
	// Deleted users must never authenticate: the credential
	// lookups (sessions, PATs, SSH keys, registry tokens, external
	// identities) filter them out, and auth.Service rejects them on the
	// password / LDAP / SSO paths. Populated by GetUserBy*; not serialized.
	Deleted bool `json:"-"`
}

// nowUTC returns a fixed-width UTC timestamp safe for lexicographic SQL
// comparison. RFC3339Nano strips trailing zeros from the fractional
// second, which makes "...:00.5Z" sort GREATER than "...:00.500001Z"
// (because 'Z' > '0' bytewise). Using a fixed 9-digit fractional makes
// every timestamp the same length, so TEXT comparison agrees with the
// actual time order. Webhook dispatcher would skip rows under this bug.
func nowUTC() string {
	return fixedUTC(time.Now())
}

func fixedUTC(t time.Time) string { return t.UTC().Format("2006-01-02T15:04:05.000000000Z07:00") }

// NowUTCExternal returns an RFC3339Nano UTC timestamp string. Exported for
// callers outside the store package that need to write timestamps directly
// (e.g. raw UPDATE statements via DB()).
func NowUTCExternal() string { return nowUTC() }

func parseTime(s string) time.Time {
	t, _ := time.Parse(time.RFC3339Nano, s)
	return t
}

func (s *Store) CreateUser(ctx context.Context, username, email, password string, isAdmin bool) (int64, error) {
	if username == "" || email == "" || password == "" {
		return 0, fmt.Errorf("username, email, password required")
	}
	hash, err := HashPassword(password)
	if err != nil {
		return 0, err
	}
	return insertUser(ctx, s.db, username, email, hash, isAdmin)
}

func insertUser(ctx context.Context, q queryRower, username, email, hash string, isAdmin bool) (int64, error) {
	now := nowUTC()
	id, err := insertID(ctx, q,
		`INSERT INTO users (username, email, password_hash, is_admin, created_at, updated_at)
		 VALUES (?, ?, ?, ?, ?, ?)`,
		username, email, hash, boolToInt(isAdmin), now, now)
	if err != nil {
		return 0, fmt.Errorf("insert user: %w", err)
	}
	return id, nil
}

func (s *Store) GetUserByID(ctx context.Context, id int64) (*User, error) {
	return s.scanUser(ctx, `WHERE id = ?`, id)
}

func (s *Store) GetUserByUsername(ctx context.Context, username string) (*User, error) {
	return s.scanUser(ctx, `WHERE username = ?`, username)
}

// GetActiveUserByID is GetUserByID for authentication paths: a soft-deleted
// (trashed) user is reported as ErrNotFound so none of their credentials
// resolve to an identity.
func (s *Store) GetActiveUserByID(ctx context.Context, id int64) (*User, error) {
	u, err := s.GetUserByID(ctx, id)
	if err != nil {
		return nil, err
	}
	if u.Deleted {
		return nil, ErrNotFound
	}
	return u, nil
}

func (s *Store) scanUser(ctx context.Context, where string, args ...any) (*User, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT id, username, email, password_hash, is_admin, created_at, updated_at, deleted_at FROM users `+where, args...)
	var u User
	var isAdmin int
	var created, updated, deletedAt string
	err := row.Scan(&u.ID, &u.Username, &u.Email, &u.PasswordHash, &isAdmin, &created, &updated, &deletedAt)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	u.IsAdmin = isAdmin != 0
	u.CreatedAt = parseTime(created)
	u.UpdatedAt = parseTime(updated)
	u.Deleted = deletedAt != ""
	return &u, nil
}

func (s *Store) ListUsers(ctx context.Context) ([]*User, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, username, email, password_hash, is_admin, created_at, updated_at FROM users WHERE deleted_at = '' ORDER BY id`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*User{}
	for rows.Next() {
		var u User
		var isAdmin int
		var created, updated string
		if err := rows.Scan(&u.ID, &u.Username, &u.Email, &u.PasswordHash, &isAdmin, &created, &updated); err != nil {
			return nil, err
		}
		u.IsAdmin = isAdmin != 0
		u.CreatedAt = parseTime(created)
		u.UpdatedAt = parseTime(updated)
		out = append(out, &u)
	}
	return out, rows.Err()
}

func boolToInt(b bool) int {
	if b {
		return 1
	}
	return 0
}

// --- Argon2id password hashing ---

const (
	argonTime    = 2
	argonMemory  = 64 * 1024
	argonThreads = 1
	argonKeyLen  = 32
	argonSaltLen = 16
)

// argonParams is the tunable part of an argon2id hash. The values used for
// a given hash are recorded in its PHC string, so verification always uses
// the parameters the hash was created with.
type argonParams struct {
	time    uint32
	memory  uint32 // KiB
	threads uint8
}

// passwordHashParams are the parameters HashPassword uses for new hashes.
// Production always runs with these defaults; only test binaries may swap
// them (see UseFastPasswordHashingForTests).
var passwordHashParams = argonParams{time: argonTime, memory: argonMemory, threads: argonThreads}

// UseFastPasswordHashingForTests switches HashPassword to deliberately weak
// argon2id parameters so test suites that create many users don't spend
// most of their time (seconds per hash under -race) in key derivation.
// Hashes stay valid PHC strings and verify normally. It panics outside a
// test binary, so production can never run with the weak parameters. Call
// it from TestMain or a test-file init() before any test runs.
func UseFastPasswordHashingForTests() {
	if !testing.Testing() {
		panic("store: UseFastPasswordHashingForTests called outside a test binary")
	}
	passwordHashParams = argonParams{time: 1, memory: 64, threads: 1}
}

// HashPassword hashes via argon2id and encodes as PHC string ($argon2id$v=19$m=...,t=...,p=...$salt$hash).
func HashPassword(password string) (string, error) {
	salt := make([]byte, argonSaltLen)
	if _, err := readRandom(salt); err != nil {
		return "", err
	}
	p := passwordHashParams
	key := argon2.IDKey([]byte(password), salt, p.time, p.memory, p.threads, argonKeyLen)
	return encodePHC(p, salt, key), nil
}

func VerifyPassword(password, encoded string) bool {
	p, salt, key, ok := decodePHC(encoded)
	if !ok {
		return false
	}
	got := argon2.IDKey([]byte(password), salt, p.time, p.memory, p.threads, uint32(len(key)))
	return constantTimeEqual(got, key)
}
