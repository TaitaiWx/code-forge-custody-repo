package store

import (
	"context"
	"database/sql"
	"database/sql/driver"
	"errors"
	"fmt"

	"github.com/jackc/pgx/v5"
	"github.com/jackc/pgx/v5/stdlib"

	"github.com/fengwenxuan/forged/internal/store/dialect"
)

// ErrPostgresReadOnly indicates a live connection that cannot accept writes.
var ErrPostgresReadOnly = errors.New("PostgreSQL session is read-only")

// openPostgres opens a Store against a postgres:// DSN using the pure-Go pgx
// driver (no CGO, so the single static binary story survives).
//
// Every connection is wrapped in rebindConn, which turns the `?` placeholders
// the store package is written with into `$N` before pgx sees the query, and
// normalizes argument types to match SQLite's storage model (see
// CheckNamedValue). This is what lets the ~1000 SQL statements in this
// package — plus the raw SQL that reaches the DB through Store.DB() — run
// unchanged on both engines.
//
// Unlike SQLite there is no separate read pool: Postgres MVCC already lets
// readers proceed concurrently with writers, so s.read stays nil and readDB()
// falls back to the shared pool.
func openPostgres(dsn string) (*Store, error) {
	cfg, err := pgx.ParseConfig(dsn)
	if err != nil {
		return nil, fmt.Errorf("parse postgres dsn: %w", err)
	}
	db := sql.OpenDB(rebindConnector{inner: stdlib.GetConnector(*cfg)})
	ctx, cancel := context.WithTimeout(context.Background(), connectTimeout)
	defer cancel()
	if err := db.PingContext(ctx); err != nil {
		_ = db.Close()
		return nil, fmt.Errorf("ping: %w", err)
	}
	// 30-200 person teams generate modest concurrency; 16 connections keeps
	// well under the default max_connections=100 even with a few replicas.
	db.SetMaxOpenConns(16)
	db.SetMaxIdleConns(8)
	return &Store{db: db, dialect: dialect.Postgres{}}, nil
}

// CheckDatabaseReady tests the same pool Forge uses to serve requests.
// PostgreSQL can answer a ping while a reused session has become read-only.
func (s *Store) CheckDatabaseReady(ctx context.Context) error {
	if !s.isPostgres() {
		return s.db.PingContext(ctx)
	}
	conn, err := s.db.Conn(ctx)
	if err != nil {
		return err
	}
	defer conn.Close()
	var readOnly string
	if err := conn.QueryRowContext(ctx, `SHOW transaction_read_only`).Scan(&readOnly); err != nil {
		return err
	}
	if readOnly == "on" {
		// Drop this pooled connection. A replacement can select the new
		// primary, and no application query is replayed by this probe.
		_ = conn.Raw(func(any) error { return driver.ErrBadConn })
		return ErrPostgresReadOnly
	}
	return nil
}

// rebindConnector wraps pgx's driver.Connector so every Conn it hands to
// database/sql is a rebindConn.
type rebindConnector struct {
	inner driver.Connector
}

func (c rebindConnector) Connect(ctx context.Context) (driver.Conn, error) {
	cn, err := c.inner.Connect(ctx)
	if err != nil {
		return nil, err
	}
	return &rebindConn{inner: cn.(*stdlib.Conn)}, nil
}

func (c rebindConnector) Driver() driver.Driver { return c.inner.Driver() }

// rebindConn delegates to *stdlib.Conn after rewriting the query text with
// dialect.RebindDollar. It implements the same optional driver interfaces
// stdlib.Conn does so database/sql keeps using the fast paths.
type rebindConn struct {
	inner *stdlib.Conn
}

var (
	_ driver.Conn               = (*rebindConn)(nil)
	_ driver.ConnBeginTx        = (*rebindConn)(nil)
	_ driver.ConnPrepareContext = (*rebindConn)(nil)
	_ driver.ExecerContext      = (*rebindConn)(nil)
	_ driver.QueryerContext     = (*rebindConn)(nil)
	_ driver.Pinger             = (*rebindConn)(nil)
	_ driver.NamedValueChecker  = (*rebindConn)(nil)
	_ driver.SessionResetter    = (*rebindConn)(nil)
)

func (c *rebindConn) Prepare(query string) (driver.Stmt, error) {
	return c.inner.Prepare(dialect.RebindDollar(query))
}

func (c *rebindConn) PrepareContext(ctx context.Context, query string) (driver.Stmt, error) {
	return c.inner.PrepareContext(ctx, dialect.RebindDollar(query))
}

func (c *rebindConn) Close() error { return c.inner.Close() }

//nolint:staticcheck // driver.Conn requires Begin; BeginTx is the real path.
func (c *rebindConn) Begin() (driver.Tx, error) { return c.inner.Begin() }

func (c *rebindConn) BeginTx(ctx context.Context, opts driver.TxOptions) (driver.Tx, error) {
	return c.inner.BeginTx(ctx, opts)
}

func (c *rebindConn) ExecContext(ctx context.Context, query string, args []driver.NamedValue) (driver.Result, error) {
	return c.inner.ExecContext(ctx, dialect.RebindDollar(query), args)
}

func (c *rebindConn) QueryContext(ctx context.Context, query string, args []driver.NamedValue) (driver.Rows, error) {
	return c.inner.QueryContext(ctx, dialect.RebindDollar(query), args)
}

func (c *rebindConn) Ping(ctx context.Context) error { return c.inner.Ping(ctx) }

func (c *rebindConn) ResetSession(ctx context.Context) error { return c.inner.ResetSession(ctx) }

// CheckNamedValue maps Go values onto the storage model the schema uses on
// both engines: booleans are 0/1 integers (SQLite has no BOOLEAN; the
// Postgres migrations keep those columns BIGINT so the Go code is
// dialect-blind). Everything else passes through to pgx's own encoding.
func (c *rebindConn) CheckNamedValue(nv *driver.NamedValue) error {
	switch v := nv.Value.(type) {
	case bool:
		nv.Value = int64(boolToInt(v))
	case sql.NullBool:
		if v.Valid {
			nv.Value = int64(boolToInt(v.Bool))
		} else {
			nv.Value = nil
		}
	}
	return c.inner.CheckNamedValue(nv)
}
