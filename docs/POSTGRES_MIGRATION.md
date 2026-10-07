# Postgres support roadmap

forged ships SQLite as its default and only persistence engine today.
This document is the playbook for adding Postgres support — for the SaaS
deployment path, or for operators who already have a managed Postgres
cluster and want to consolidate.

**Status**: dialect scaffold complete (round 29). Conversion of call
sites is incremental — Postgres works for everything that already goes
through `Store.Dialect()`. Direct SQL strings with hardcoded `?` and
SQLite-specific syntax still need conversion.

---

## What's done

- **`internal/store/dialect/`**: full SQLite + Postgres implementations
  of the Dialect interface. 100% test coverage including cross-dialect
  shape-parity tests.
- **`Store.Dialect()`**: every Store call site can now reach the active
  dialect and emit portable SQL.
- **`dialect.FromDSN(dsn)`**: chooses SQLite or Postgres from a DSN
  string. `postgres://...` and `postgresql://...` → Postgres; everything
  else (file paths, `file:`, `sqlite:`, `:memory:`) → SQLite.
- **`dialect.DriverName(d)`**: returns the `database/sql` driver name
  (`sqlite` or `pgx`) for a given Dialect.

---

## What's not done (conversion checklist)

Every place that emits SQL needs to be audited. Categories:

### Category A — already portable (no work needed)

Static SQL with `?` placeholders against tables that exist in both
dialects' schema. The SQLite driver accepts `?`; the pgx driver does
NOT (use `$N`), so for Postgres these need rewriting via
`dialect.Placeholder(n)`. But the SQL shape is otherwise fine.

### Category B — needs Dialect routing

These constructs are SQLite-specific and must call the Dialect:

| SQLite syntax | Use this method instead |
|---|---|
| `INSERT ... ON CONFLICT(x) DO UPDATE` | `s.Dialect().UpsertSQL(...)` |
| `INSERT OR IGNORE ...` | `s.Dialect().IgnoreConflictSQL()` |
| `rowid IN (SELECT rowid FROM x_fts WHERE x_fts MATCH ?)` | `s.Dialect().FullTextSearchSQL(...)` |
| `strftime('%Y-%m-%dT%H:%M:%fZ', 'now')` | `s.Dialect().CurrentTimestampSQL()` |
| hardcoded `?` placeholders in dynamic queries | `s.Dialect().Placeholder(n)` |

### Category C — schema differences (needs migration variants)

Some SQLite features don't map directly. These need parallel
`migrations/postgres/NNNN_*.sql` files:

- `INTEGER PRIMARY KEY AUTOINCREMENT` → `BIGSERIAL PRIMARY KEY`
- `TEXT` (defaults to UTF-8) → `TEXT` (same, but length-checks differ)
- `JSON` (text in SQLite) → `JSONB` (native in Postgres) — affects
  queries on `payload->>'key'`
- `BLOB` → `BYTEA`
- FTS5 virtual tables → `tsvector` generated columns + GIN indexes
- `CREATE INDEX IF NOT EXISTS` — supported in both, no change
- `WITHOUT ROWID` → drop (Postgres has no equivalent)

### Audit findings

Run this to find call sites that need conversion:

```bash
cd backend
# SQLite-specific INSERT idioms
rg -n 'INSERT OR IGNORE|INSERT OR REPLACE' internal/store/

# strftime is SQLite-only
rg -n "strftime\(" internal/store/

# FTS5 MATCH operator
rg -n '_fts MATCH|MATCH \?' internal/store/

# rowid is a SQLite-specific column (Postgres has ctid, but it's not portable)
rg -n '\browid\b' internal/store/

# ON CONFLICT ... DO UPDATE without going through dialect
rg -n 'ON CONFLICT.*DO UPDATE' internal/store/ | rg -v 'dialect|UpsertSQL'
```

The first PR per audit category should:
1. Add the call site to `dialect.Dialect` if needed.
2. Convert all call sites in a single file (minimize blast radius).
3. Add a `migrations/postgres/NNNN_*.sql` variant if schema diverges.
4. Add a `go test ./internal/store/...` run that passes against
   `PGURL=postgres://localhost/forged_test` in CI when set.

---

## Wiring `pgx` (when ready)

```go
import (
    _ "github.com/jackc/pgx/v5/stdlib"  // registers "pgx" driver
)

func Open(dsn string) (*Store, error) {
    d, err := dialect.FromDSN(dsn)
    if err != nil { return nil, err }
    db, err := sql.Open(dialect.DriverName(d), dsn)
    if err != nil { return nil, err }
    // ... per-dialect connection pragmas ...
    return &Store{db: db, dialect: d}, nil
}
```

`go.mod` will need `github.com/jackc/pgx/v5` added. We've deliberately
not added it yet to keep the SQLite-only deployment dependency-free.

---

## Schema migrations directory layout

Today:
```
internal/store/migrations/
  0001_users.sql
  0002_repos.sql
  ...
```

Future:
```
internal/store/migrations/
  sqlite/
    0001_users.sql      # uses INTEGER PRIMARY KEY AUTOINCREMENT, JSON as TEXT
    ...
  postgres/
    0001_users.sql      # uses BIGSERIAL, JSONB, tsvector
    ...
```

`Store.Migrate()` will pick the directory based on `Store.dialect`.
Migration NUMBERS stay in sync across dialects — that lets us share the
schema_version tracking and gives operators a single "we're at v42"
answer.

---

## Why incremental

We deliberately do NOT block on a full Postgres conversion because:

1. 30-200-person teams (the primary deployment target) get strictly
   better behavior from SQLite WAL on local disk than from a managed
   Postgres cluster with network round-trips. We don't want to introduce
   a regression for the 90% case.
2. A "Postgres mode that mostly works" is worse than no Postgres mode at
   all — silent bugs surface in production. Better to convert call
   sites + add per-call-site integration tests, then flip the switch.
3. The dialect scaffold + 100% test coverage means new code being
   written is already portable; the migration is from "existing 31
   files" not "everything plus all future writes".

---

## Tracking

When converting a file, update the table below. The goal isn't 100% of
files — it's 100% of files that emit non-portable SQL.

| File | Status | Notes |
|---|---|---|
| `internal/store/users.go` | partial | `nowUTC()` fixed (round 26); CRUD uses `?` placeholders that work in both — needs dialect-aware INSERT for Postgres |
| `internal/store/repos.go` | TODO | upserts on (owner_id, name) |
| `internal/store/account_recovery.go` | TODO | webhook_deliveries — has `next_run_at <= now` text-compare (relevant: nowUTC fix) |
| `internal/store/trash.go` | done | uses Go time formatting + simple WHERE; portable |
| `internal/store/org_policy.go` | done | covered by tests round 27; portable |
| ... | ... | (audit pending; see commands above) |
