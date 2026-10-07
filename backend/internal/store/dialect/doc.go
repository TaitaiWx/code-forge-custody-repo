// Package dialect abstracts SQL-engine-specific syntax so business code in
// internal/store/*.go can stop hardcoding SQLite-only constructs.
//
// Why this package exists
// ───────────────────────
// forged currently runs on SQLite. That's the right call for the project's
// stated audience (30–200 person teams, single-binary deploy). It is NOT the
// right call for the future SaaS deployment the same project plans to offer.
// Switching engines later is cheap if dialect-specific SQL is funneled through
// one place; it is brutally expensive if `INSERT OR REPLACE`, FTS5 MATCH, and
// `?` placeholders are sprinkled across 31 files (which is today's state —
// `grep -rE 'INSERT OR REPLACE|FTS5|COLLATE NOCASE'` returns 77 hits).
//
// What this package does NOT do
// ─────────────────────────────
//  1. It does NOT introduce an ORM. Raw SQL stays raw SQL. Only the dialect-
//     specific FRAGMENTS are abstracted.
//  2. It does NOT immediately rewrite all 77 hits. Migration is incremental —
//     new code uses the dialect; old code is converted as it gets touched for
//     other reasons. (See "Migration plan" below.)
//  3. It does NOT make migration files portable. Schema migrations remain
//     dialect-specific files; the plan is to split them into
//     `migrations/sqlite/NNNN_*.sql` and `migrations/postgres/NNNN_*.sql`
//     when the second dialect lands. For now, only sqlite/ is populated.
//
// What this package DOES guarantee
// ────────────────────────────────
//   - A `Dialect` interface with the exact set of operations that differ
//     between engines. Adding a Postgres implementation later means
//     implementing this interface — no business code changes.
//   - A `SQLite` implementation that is the dialect for every method call
//     today. Pass it into store.New() and behavior is identical to the
//     pre-dialect code.
//   - Static enforcement: business code that takes a `dialect.Dialect`
//     argument cannot accidentally hardcode SQLite-only SQL.
//
// Migration plan (4-phase, ~3-5 days CC work)
// ───────────────────────────────────────────
//
//	Phase 1 (this commit):  Define interface + SQLite impl + one working
//	                        example (UpsertSearch). Total: ~200 LOC. No
//	                        existing call sites converted.
//
//	Phase 2:                Convert hot-path tables (users, repos, prs, jobs)
//	                        to use Dialect for INSERT OR REPLACE / ON CONFLICT.
//	                        ~10 call sites, ~1 day CC.
//
//	Phase 3:                Convert FTS5 search to use Dialect.FullTextSearchSQL
//	                        and Dialect.FullTextCreateSQL. Search is the most
//	                        SQLite-specific part of the codebase; isolating
//	                        it now means the Postgres dialect can target
//	                        pg_trgm / tsvector cleanly. ~1 day CC.
//
//	Phase 4:                Split migrations/ into migrations/sqlite/ +
//	                        migrations/postgres/. Update store.Migrate to
//	                        select via the active dialect. Implement
//	                        Postgres dialect against migrations/postgres/
//	                        for the first time. ~2-3 days CC.
//
// After phase 4 the project can be deployed against either SQLite (single
// binary, "30-200 person team" mode) or Postgres (SaaS mode, multi-tenant,
// horizontal-scale) without touching business code.
package dialect
