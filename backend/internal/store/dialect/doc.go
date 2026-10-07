// Package dialect abstracts SQL-engine-specific syntax so business code in
// internal/store/*.go does not hardcode SQLite-only constructs.
//
// forged runs on SQLite by default (30–200 person teams, single-binary
// deploy) and on Postgres when configured with a postgres:// DSN
// (FORGED_DB_DRIVER=postgres + FORGED_DATABASE_URL). Both engines run the
// same store code; this package holds the pieces that genuinely differ.
//
// How portability is achieved
// ───────────────────────────
//  1. Placeholders: store SQL is written once with `?`. On Postgres every
//     connection is wrapped (internal/store/postgres.go) so RebindDollar
//     rewrites `?` to `$N` before pgx sees the query. String literals,
//     quoted identifiers, dollar-quoted bodies and comments are skipped.
//  2. Inserted ids: sql.Result.LastInsertId is not used (pgx does not
//     support it); store.insertID appends `RETURNING id`, which SQLite
//     (3.35+) and Postgres both accept.
//  3. Syntax: only ANSI forms common to both engines are used — `ON CONFLICT
//     ... DO NOTHING / DO UPDATE SET col = excluded.col`, no `INSERT OR
//     IGNORE/REPLACE`, no datetime()/strftime() (timestamps are formatted in
//     Go and stored as TEXT), booleans stored as 0/1 integers.
//  4. Full-text search: SQLite uses FTS5 virtual tables; Postgres uses a
//     generated tsvector column + GIN index. store/search.go branches on the
//     dialect for those three queries only.
//  5. Schema: migrations are dialect-specific files with identical version
//     numbers — store/migrations/NNNN_*.sql (SQLite) and
//     store/migrations/postgres/NNNN_*.sql (Postgres). A test enforces that
//     every SQLite migration has a Postgres twin.
//
// What this package does NOT do: it is not an ORM. Raw SQL stays raw SQL;
// only the fragments that differ between engines are abstracted.
package dialect
