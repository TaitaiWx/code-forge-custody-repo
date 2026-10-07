# Postgres support

forged ships SQLite as its default persistence engine — a single file under
the data dir, no external service, the right choice for 30–200 person teams.
Postgres is a supported alternative backend for operators who already run a
managed Postgres cluster, want point-in-time recovery from their DBA tooling,
or need several app replicas against one database (future SaaS mode).

**Status**: implemented. The whole store layer runs on both engines from one
copy of the SQL, and the full store test suite passes on SQLite and on
Postgres 16 (275 tests passed against Postgres, 1 SQLite-only test skipped,
`go test -race`).

---

## Enabling Postgres

```bash
export FORGED_DB_DRIVER=postgres
export FORGED_DATABASE_URL='postgres://forged:secret@db.internal:5432/forged?sslmode=require'
forged serve
```

- `FORGED_DATABASE_URL` alone is enough if it starts with `postgres://` or
  `postgresql://`; `FORGED_DB_DRIVER` is then inferred.
- `FORGED_DB_DRIVER=postgres` without a valid postgres URL is a startup error
  (no silent fallback to SQLite).
- Unset / `FORGED_DB_DRIVER=sqlite`: unchanged behaviour, `<data-dir>/forged.db`.
- Migrations run automatically on start (same as SQLite) and are tracked in
  `schema_version` with the same version numbers on both engines.
- Requirements: Postgres 13+ (generated columns, trusted `citext`). The
  connecting role must be able to `CREATE EXTENSION citext` on first migrate
  (database owners can, since `citext` is a trusted extension), or a DBA
  can pre-create it.
- Driver: `github.com/jackc/pgx/v5/stdlib` — pure Go, the binary stays
  CGO-free and static.

Git repositories, LFS objects, artifacts etc. still live under the data dir;
only relational state moves to Postgres.

---

## How the code stays portable

| Concern | SQLite | Postgres | Where |
|---|---|---|---|
| Placeholders | `?` | `$N` — rewritten per query by a connection wrapper (`dialect.RebindDollar`, skips literals/comments) | `store/postgres.go`, `store/dialect/rebind.go` |
| New row id | `INSERT ... RETURNING id` (SQLite 3.35+) | same | `store.insertID` (replaced all 42 `LastInsertId` call sites) |
| Upserts | `ON CONFLICT (...) DO UPDATE SET c = excluded.c` / `DO NOTHING` | same | `INSERT OR IGNORE` removed everywhere |
| Booleans | `INTEGER` 0/1 | `BIGINT` 0/1; Go `bool` args mapped to 0/1 in the wrapper's `CheckNamedValue` | `store/postgres.go` |
| Timestamps | `TEXT`, RFC 3339 formatted in Go | same | no `datetime()`/`strftime()` in queries |
| Case-insensitive names | `COLLATE NOCASE` | `CITEXT` (users.username, users.email, orgs.name) | migrations |
| Full-text search | FTS5 virtual tables, `MATCH`, `snippet()`, `rank` | plain tables + generated `tsvector` + GIN, `to_tsquery('simple', ...)` prefix match, `ts_headline`, `ts_rank` | `store/search.go` (3 queries branch on dialect) |
| Concurrency | single writer connection serializes transactions | MVCC; read-then-write hot spots made explicit: counters use `UPDATE ... RETURNING`, job-log seq takes `SELECT ... FOR UPDATE`, runner claim is a compare-and-swap `UPDATE` | `repos.go`, `pipelines.go`, `runner_dispatch.go` |
| Pools | 1 writer + 8-conn read-only pool | one pool (16 conns) | `store.Open` |
| `PRAGMA optimize` | yes | no-op (autovacuum/autoanalyze) | `Store.Optimize` |

### Schema

```
internal/store/migrations/NNNN_*.sql            # SQLite (historical location)
internal/store/migrations/postgres/NNNN_*.sql   # Postgres twin, same NNNN
```

Type mapping used for the Postgres set: `INTEGER → BIGINT`,
`INTEGER PRIMARY KEY AUTOINCREMENT → BIGSERIAL PRIMARY KEY`, `BLOB → BYTEA`,
`REAL → DOUBLE PRECISION`, `TEXT COLLATE NOCASE → CITEXT`. `file_index` and
`entity_index` (FTS5 on SQLite) are regular tables with a generated `fts`
column on Postgres.

`TestMigrations_PostgresParity` fails if a SQLite migration has no Postgres
twin (or vice versa). **When adding migration NNNN, add both files.**

---

## Running the tests against Postgres

The store suite runs on SQLite by default. Point it at any Postgres database
to run the identical suite there; each test gets its own throwaway schema
(no `CREATE DATABASE` privilege needed):

```bash
cd backend
FORGED_TEST_POSTGRES_URL='postgres://postgres@localhost:5432/forged_test?sslmode=disable' \
  go test -race ./internal/store/...
```

Quick local Postgres without Docker (Homebrew):

```bash
initdb -D /tmp/forged-pg -U postgres --auth=trust
pg_ctl -D /tmp/forged-pg -o "-p 5432" start
createdb -U postgres forged_test
```

`TestPortability_Smoke` drives every store method that lacks a dedicated
test, and `TestPortability_ConcurrentAllocation` checks issue numbers and
job-log sequences stay unique under concurrent writers — both are aimed at
catching engine differences.

---

## Known gaps

- **Backups**: `forged backup` / the backup scheduler archive the data dir,
  which no longer contains the database in Postgres mode. Use `pg_dump` /
  your provider's PITR for the database; forged's backup still covers repos.
- **`forged replicate` (Litestream)** is SQLite-only by nature.
- **Admin system page** reports the SQLite file size; in Postgres mode it
  shows nothing for the DB size.
- **Other read-then-write transactions** (e.g. review dismissal, org
  creation) rely on unique constraints rather than explicit row locks on
  Postgres. That is correct but can surface as a constraint error instead
  of a silent serialization under heavy contention.
- **Data migration SQLite → Postgres** is not automated. Fresh installs can
  start on either engine; moving an existing instance requires an export /
  import (e.g. `pgloader`) followed by `SELECT setval(...)` on the sequences.
- Handler-level tests (`internal/http`) still run on SQLite only; the SQL
  they reach via `Store.DB()` was reviewed and is portable.
