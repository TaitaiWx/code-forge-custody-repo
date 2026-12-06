package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"encoding/hex"
	"fmt"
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

func init() {
	// Production argon2id parameters cost ~0.75s per hash under -race;
	// the suite creates hundreds of users. See UseFastPasswordHashingForTests.
	UseFastPasswordHashingForTests()
}

// The migrated SQLite template: built once per test binary, then every
// newTestStore gets a byte copy instead of re-running all migrations
// (~1.3s each under -race). Mirrors internal/store/storetest, which this
// package can't import (cycle).
var (
	sqliteTemplateOnce sync.Once
	sqliteTemplate     []byte
	sqliteTemplateErr  error
)

func writeMigratedSQLite(t *testing.T, path string) {
	t.Helper()
	sqliteTemplateOnce.Do(func() {
		dir, err := os.MkdirTemp("", "forged-store-template-")
		if err != nil {
			sqliteTemplateErr = err
			return
		}
		defer os.RemoveAll(dir)
		st, err := Open(filepath.Join(dir, "migrate.db"))
		if err != nil {
			sqliteTemplateErr = err
			return
		}
		defer st.Close()
		ctx := context.Background()
		if err := st.Migrate(ctx); err != nil {
			sqliteTemplateErr = fmt.Errorf("migrate template: %w", err)
			return
		}
		out := filepath.Join(dir, "template.db")
		if _, err := st.DB().ExecContext(ctx, `VACUUM INTO ?`, out); err != nil {
			sqliteTemplateErr = fmt.Errorf("vacuum template: %w", err)
			return
		}
		sqliteTemplate, sqliteTemplateErr = os.ReadFile(out)
	})
	if sqliteTemplateErr != nil {
		t.Fatalf("sqlite template: %v", sqliteTemplateErr)
	}
	if err := os.WriteFile(path, sqliteTemplate, 0o600); err != nil {
		t.Fatalf("write test db: %v", err)
	}
}

var pgTestSetup sync.Once
var pgTestSetupErr error

// pgDDLMu serializes the DDL-heavy steps on Postgres — migrating a fresh
// schema and dropping it. Each takes hundreds of relation locks; with the
// suite running t.Parallel, concurrent runs exhaust a default server's
// shared lock table ("out of shared memory", max_locks_per_transaction).
// Test bodies themselves still run in parallel.
var pgDDLMu sync.Mutex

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
		pgDDLMu.Lock()
		defer pgDDLMu.Unlock()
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
