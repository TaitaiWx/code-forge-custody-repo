package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"net/url"
	"os"
	"path/filepath"
	"sync"
	"testing"

	_ "github.com/jackc/pgx/v5/stdlib"
)

// The store suite runs against SQLite by default. Set
//
//	FORGED_TEST_POSTGRES_URL=postgres://user:pass@localhost:5432/forged_test
//
// to run the same tests against Postgres instead. Each test gets its own
// throwaway schema (search_path), so tests stay isolated without needing
// CREATE DATABASE privileges; the schema is dropped on cleanup.
const testPostgresEnv = "FORGED_TEST_POSTGRES_URL"

func testPostgresURL() string { return os.Getenv(testPostgresEnv) }

var pgTestSetup sync.Once
var pgTestSetupErr error

// testDSN returns a DSN for a fresh, empty database: a temp SQLite file, or a
// new Postgres schema when FORGED_TEST_POSTGRES_URL is set.
func testDSN(t *testing.T) string {
	t.Helper()
	base := testPostgresURL()
	if base == "" {
		return filepath.Join(t.TempDir(), "test.db")
	}
	admin, err := sql.Open("pgx", base)
	if err != nil {
		t.Fatalf("open postgres: %v", err)
	}
	defer admin.Close()
	ctx := context.Background()
	pgTestSetup.Do(func() {
		// citext must live in a schema every per-test search_path includes;
		// otherwise the first test's schema would own it and dropping that
		// schema would take the extension with it.
		_, pgTestSetupErr = admin.ExecContext(ctx, `CREATE EXTENSION IF NOT EXISTS citext SCHEMA public`)
	})
	if pgTestSetupErr != nil {
		t.Fatalf("postgres test setup: %v", pgTestSetupErr)
	}
	var rnd [6]byte
	_, _ = rand.Read(rnd[:])
	schema := "forged_t_" + hex.EncodeToString(rnd[:])
	if _, err := admin.ExecContext(ctx, `CREATE SCHEMA `+schema); err != nil {
		t.Fatalf("create schema: %v", err)
	}
	t.Cleanup(func() {
		db, err := sql.Open("pgx", base)
		if err != nil {
			return
		}
		defer db.Close()
		_, _ = db.ExecContext(context.Background(), `DROP SCHEMA `+schema+` CASCADE`)
	})
	u, err := url.Parse(base)
	if err != nil {
		t.Fatalf("parse %s: %v", testPostgresEnv, err)
	}
	q := u.Query()
	q.Set("search_path", schema+",public")
	u.RawQuery = q.Encode()
	return u.String()
}

// skipOnPostgres skips tests that exercise SQLite-only behavior (file
// layout, PRAGMAs, the raw sqlite driver).
func skipOnPostgres(t *testing.T) {
	t.Helper()
	if testPostgresURL() != "" {
		t.Skip("SQLite-specific test; skipped when " + testPostgresEnv + " is set")
	}
}
