// Package storetest provides fast store fixtures for tests in other
// packages. Importing it is test-only by convention (nothing in a production
// build path imports it).
//
// Two things dominate store-backed test time, especially under -race:
// running every migration for each fresh database, and argon2id password
// hashing with production parameters. storetest migrates one template
// database per test binary and hands each test a byte copy of it, and
// switches password hashing to cheap test parameters on import.
package storetest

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

	"github.com/fengwenxuan/forged/internal/store"
)

func init() {
	// Panics outside a test binary — storetest must only be imported by tests.
	store.UseFastPasswordHashingForTests()
}

var (
	templateOnce sync.Once
	templateDB   []byte
	templateErr  error
)

// buildTemplate migrates a scratch SQLite database once per process and
// keeps a compacted single-file copy (VACUUM INTO: no -wal/-shm sidecars)
// in memory, so no temp files outlive the test binary.
func buildTemplate() ([]byte, error) {
	templateOnce.Do(func() {
		dir, err := os.MkdirTemp("", "forged-storetest-")
		if err != nil {
			templateErr = err
			return
		}
		defer os.RemoveAll(dir)
		st, err := store.Open(filepath.Join(dir, "migrate.db"))
		if err != nil {
			templateErr = fmt.Errorf("open template: %w", err)
			return
		}
		defer st.Close()
		ctx := context.Background()
		if err := st.Migrate(ctx); err != nil {
			templateErr = fmt.Errorf("migrate template: %w", err)
			return
		}
		out := filepath.Join(dir, "template.db")
		if _, err := st.DB().ExecContext(ctx, `VACUUM INTO ?`, out); err != nil {
			templateErr = fmt.Errorf("vacuum template: %w", err)
			return
		}
		templateDB, templateErr = os.ReadFile(out)
	})
	return templateDB, templateErr
}

// WriteMigrated writes a fully migrated, empty SQLite database to path.
func WriteMigrated(tb testing.TB, path string) {
	tb.Helper()
	data, err := buildTemplate()
	if err != nil {
		tb.Fatalf("storetest: %v", err)
	}
	if err := os.WriteFile(path, data, 0o600); err != nil {
		tb.Fatalf("storetest: write db: %v", err)
	}
}

// PostgresSchema gives a test with its own repository directory an isolated
// schema. Register it before opening store connections so cleanup closes
// those connections before removing the schema.
func PostgresSchema(tb testing.TB, dsn string) string {
	tb.Helper()
	if dsn == "" {
		return ""
	}
	u, err := url.Parse(dsn)
	if err != nil {
		tb.Fatalf("parse PostgreSQL test URL: %v", err)
	}
	admin, err := sql.Open("pgx", dsn)
	if err != nil {
		tb.Fatalf("open PostgreSQL test database: %v", err)
	}
	defer admin.Close()
	ctx := context.Background()
	if _, err := admin.ExecContext(ctx, "CREATE EXTENSION IF NOT EXISTS citext SCHEMA public"); err != nil {
		tb.Fatalf("prepare PostgreSQL test extensions: %v", err)
	}
	var random [8]byte
	if _, err := rand.Read(random[:]); err != nil {
		tb.Fatal(err)
	}
	schema := "forge_http_" + hex.EncodeToString(random[:])
	if _, err := admin.ExecContext(ctx, "CREATE SCHEMA "+schema); err != nil {
		tb.Fatalf("create PostgreSQL test schema: %v", err)
	}
	tb.Cleanup(func() {
		admin, err := sql.Open("pgx", dsn)
		if err != nil {
			tb.Errorf("open PostgreSQL for test cleanup: %v", err)
			return
		}
		defer admin.Close()
		if _, err := admin.ExecContext(context.Background(), "DROP SCHEMA "+schema+" CASCADE"); err != nil {
			tb.Errorf("drop PostgreSQL test schema: %v", err)
		}
	})
	params := u.Query()
	params.Set("search_path", schema+",public")
	u.RawQuery = params.Encode()
	return u.String()
}
