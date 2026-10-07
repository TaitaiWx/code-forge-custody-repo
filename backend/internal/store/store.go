// Package store is the persistence layer.
//
// Two backends share this code: SQLite via modernc (default; no CGO, single
// binary) and Postgres via pgx (also pure Go), selected by the DSN passed to
// Open. SQL is written once with `?` placeholders and ANSI upsert syntax;
// the few engine-specific pieces live in the `dialect` subpackage,
// postgres.go (placeholder rebinding connection wrapper) and the per-dialect
// migration sets. See docs/DEPLOY.md (PostgreSQL section).
package store

import (
	"context"
	"database/sql"
	"embed"
	"fmt"
	"io/fs"
	"sort"
	"strings"
	"time"

	_ "modernc.org/sqlite"

	"github.com/fengwenxuan/forged/internal/store/dialect"
)

//go:embed migrations/*.sql migrations/postgres/*.sql
var migrationsFS embed.FS

// connectTimeout bounds the initial Ping against a network database.
const connectTimeout = 10 * time.Second

type Store struct {
	db      *sql.DB         // single-writer (serialized writes)
	read    *sql.DB         // read-only pool for concurrent SELECTs
	dialect dialect.Dialect // SQL dialect for portable upsert/FTS/etc.
}

// Dialect returns the SQL dialect this Store is talking. Callers that
// build dynamic SQL (variable column lists, FTS queries) MUST route
// through Dialect to stay portable; static queries with hardcoded `?`
// placeholders still work because the SQLite driver accepts them and
// future Postgres support will require those call sites to be migrated.
func (s *Store) Dialect() dialect.Dialect {
	if s.dialect == nil {
		return dialect.SQLite{}
	}
	return s.dialect
}

// Open opens the store described by dsn. A postgres:// or postgresql:// URL
// selects the Postgres backend (pgx, pure Go); anything else is treated as a
// SQLite file path — the default, single-binary deployment.
func Open(dsn string) (*Store, error) {
	d, err := dialect.FromDSN(dsn)
	if err != nil {
		return nil, err
	}
	if d.Name() == "postgres" {
		return openPostgres(dsn)
	}
	return openSQLite(dsn)
}

func openSQLite(path string) (*Store, error) {
	// Writer connection: single connection, all writes serialized.
	// WAL+NORMAL is the recommended high-throughput, crash-safe combo.
	// cache_size is in negative KB (so -65536 = 64 MiB shared page cache).
	writeDSN := fmt.Sprintf(
		"file:%s?"+
			"_pragma=journal_mode(WAL)"+
			"&_pragma=synchronous(NORMAL)"+
			"&_pragma=foreign_keys(ON)"+
			"&_pragma=busy_timeout(5000)"+
			"&_pragma=temp_store(MEMORY)"+
			"&_pragma=cache_size(-65536)"+
			"&_pragma=mmap_size(268435456)", // 256 MiB mmap window
		path,
	)
	db, err := sql.Open("sqlite", writeDSN)
	if err != nil {
		return nil, fmt.Errorf("open: %w", err)
	}
	if err := db.Ping(); err != nil {
		db.Close()
		return nil, fmt.Errorf("ping: %w", err)
	}
	db.SetMaxOpenConns(1)

	// Reader pool: WAL allows readers to proceed concurrently with the writer
	// without blocking. Open a separate *sql.DB with mode=ro and a real pool
	// so listings / search / health checks don't queue behind a slow write.
	readDSN := fmt.Sprintf(
		"file:%s?mode=ro"+
			"&_pragma=busy_timeout(5000)"+
			"&_pragma=cache_size(-32768)"+
			"&_pragma=mmap_size(268435456)"+
			"&_pragma=query_only(true)",
		path,
	)
	rd, err := sql.Open("sqlite", readDSN)
	if err == nil {
		// Best-effort; if the read pool fails (e.g. db not yet created on first
		// migrate), fall back to using the writer for reads too.
		if pingErr := rd.Ping(); pingErr != nil {
			_ = rd.Close()
			rd = nil
		} else {
			rd.SetMaxOpenConns(8)
			rd.SetMaxIdleConns(4)
		}
	}
	return &Store{db: db, read: rd, dialect: dialect.SQLite{}}, nil
}

// readDB returns the read-only pool when available, else the writer.
// Use it only for SELECTs that don't need read-after-write guarantees from
// the same goroutine. (For ones that do — e.g. read your own insert — keep
// using DB().)
func (s *Store) readDB() *sql.DB {
	if s.read != nil {
		return s.read
	}
	return s.db
}

// Optimize runs `PRAGMA optimize` to let SQLite re-plan based on recent stats.
// Safe to call periodically (e.g. on shutdown or daily). No-op if db is nil.
func (s *Store) Optimize(ctx context.Context) error {
	if s.db == nil || s.isPostgres() {
		// Postgres re-plans via autovacuum/autoanalyze on its own.
		return nil
	}
	_, err := s.db.ExecContext(ctx, `PRAGMA optimize`)
	return err
}

func (s *Store) DB() *sql.DB { return s.db }

// isPostgres reports whether the store talks to Postgres. Only the few code
// paths with genuinely different SQL (full-text search, migrations) branch
// on it; everything else is shared.
func (s *Store) isPostgres() bool { return s.Dialect().Name() == "postgres" }

// queryRower is satisfied by *sql.DB and *sql.Tx.
type queryRower interface {
	QueryRowContext(ctx context.Context, query string, args ...any) *sql.Row
}

// insertID executes an INSERT and returns the id of the affected row via
// `RETURNING id`. This replaces sql.Result.LastInsertId, which pgx does not
// support. SQLite has supported RETURNING since 3.35, so both engines share
// the code path. For `ON CONFLICT ... DO UPDATE` upserts it returns the id of
// the updated row (LastInsertId on SQLite returned a stale rowid in that
// case). If the insert is skipped by `ON CONFLICT DO NOTHING` the error is
// sql.ErrNoRows.
func insertID(ctx context.Context, q queryRower, query string, args ...any) (int64, error) {
	query = strings.TrimRight(strings.TrimSpace(query), ";")
	var id int64
	if err := q.QueryRowContext(ctx, query+" RETURNING id", args...).Scan(&id); err != nil {
		return 0, err
	}
	return id, nil
}

// migrationsDir is the embedded directory holding this dialect's migration
// set. SQLite keeps the historical top-level location; Postgres has a twin
// set with identical version numbers under migrations/postgres.
func (s *Store) migrationsDir() string {
	if s.isPostgres() {
		return "migrations/postgres"
	}
	return "migrations"
}

func (s *Store) Close() error {
	if s.read != nil {
		_ = s.read.Close()
	}
	if s.db == nil {
		return nil
	}
	return s.db.Close()
}

// Migrate applies all embedded migrations under migrations/NNNN_*.sql in order.
// Each filename's leading integer is the version. A schema_version row is inserted
// after each successful application; previously applied versions are skipped.
func (s *Store) Migrate(ctx context.Context) error {
	// Bootstrap: schema_version table must exist before we can read it.
	if _, err := s.db.ExecContext(ctx, `CREATE TABLE IF NOT EXISTS schema_version (version INTEGER PRIMARY KEY)`); err != nil {
		return fmt.Errorf("bootstrap schema_version: %w", err)
	}

	applied := map[int]bool{}
	rows, err := s.db.QueryContext(ctx, `SELECT version FROM schema_version`)
	if err != nil {
		return fmt.Errorf("read schema_version: %w", err)
	}
	for rows.Next() {
		var v int
		if err := rows.Scan(&v); err != nil {
			rows.Close()
			return err
		}
		applied[v] = true
	}
	rows.Close()

	dir := s.migrationsDir()
	entries, err := fs.ReadDir(migrationsFS, dir)
	if err != nil {
		return fmt.Errorf("list migrations: %w", err)
	}
	type mig struct {
		v    int
		name string
	}
	var migs []mig
	for _, e := range entries {
		if e.IsDir() || !endsWith(e.Name(), ".sql") {
			continue
		}
		var v int
		if _, err := fmt.Sscanf(e.Name(), "%04d_", &v); err != nil {
			continue
		}
		migs = append(migs, mig{v: v, name: e.Name()})
	}
	sort.Slice(migs, func(i, j int) bool { return migs[i].v < migs[j].v })

	for _, m := range migs {
		if applied[m.v] {
			continue
		}
		body, err := fs.ReadFile(migrationsFS, dir+"/"+m.name)
		if err != nil {
			return fmt.Errorf("read %s: %w", m.name, err)
		}
		tx, err := s.db.BeginTx(ctx, nil)
		if err != nil {
			return err
		}
		if _, err := tx.ExecContext(ctx, string(body)); err != nil {
			tx.Rollback()
			return fmt.Errorf("apply %s: %w", m.name, err)
		}
		if _, err := tx.ExecContext(ctx, `INSERT INTO schema_version(version) VALUES (?)`, m.v); err != nil {
			tx.Rollback()
			return fmt.Errorf("record %s: %w", m.name, err)
		}
		if err := tx.Commit(); err != nil {
			return err
		}
	}
	return nil
}

func endsWith(s, suffix string) bool {
	return len(s) >= len(suffix) && s[len(s)-len(suffix):] == suffix
}
