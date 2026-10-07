package dialect

// Dialect is the surface area of SQL syntax that differs between SQLite and
// every other engine we might target (Postgres being the immediate next).
//
// Add a method here when — and only when — you encounter a piece of business
// code that hardcodes SQLite-specific syntax. Do not preemptively add methods
// for hypothetical future divergence; that just creates surface area without
// solving a problem.
type Dialect interface {
	// Name is the dialect identifier ("sqlite", "postgres"). Used in logs and
	// for selecting per-dialect migration directories.
	Name() string

	// Placeholder returns the parameter placeholder for argument index n
	// (1-based). SQLite returns "?" regardless of n; Postgres returns "$n".
	//
	// Callers building dynamic SQL with a variable arg count must use this
	// instead of hardcoding "?". For static SQL with a known arg count,
	// keep using "?" — the sql package will rewrite for Postgres via the
	// pgx driver's autoconvert.
	Placeholder(n int) string

	// UpsertSQL builds an `INSERT ... ON CONFLICT (cols) DO UPDATE SET ...`
	// statement portable across dialects.
	//
	//   table      — target table name (no quoting; caller must trust input)
	//   insertCols — columns being inserted (in placeholder order)
	//   conflictCols — columns forming the conflict target
	//   updateCols — columns to update on conflict (subset of insertCols)
	//
	// Returns: a SQL string with positional placeholders bound to the dialect
	// (`?` for SQLite, `$1, $2, ...` for Postgres).
	UpsertSQL(table string, insertCols, conflictCols, updateCols []string) string

	// FullTextSearchSQL builds a portable "search rows in `table` where any
	// of `columns` matches `query`" expression. SQLite uses FTS5 virtual
	// tables (which must have been declared in a migration); Postgres uses
	// pg_trgm or to_tsvector. The query string itself is dialect-specific
	// (Postgres takes `tsquery` syntax); callers MUST pass a query that has
	// already been normalized via Dialect.NormalizeSearchQuery.
	//
	// Returns the SQL fragment that goes inside a WHERE clause:
	//   "rowid IN (SELECT rowid FROM <table>_fts WHERE <table>_fts MATCH ?)"
	FullTextSearchSQL(table string, columns []string) string

	// NormalizeSearchQuery converts a user-typed search string into the
	// dialect's expected syntax. Both dialects strip whitespace and reject
	// empty input; SQLite passes through the FTS5 token grammar (so users
	// can type `foo bar` or `"exact phrase"`); Postgres converts to
	// to_tsquery format and escapes user input safely.
	NormalizeSearchQuery(raw string) (string, error)

	// CurrentTimestampSQL returns the dialect-specific expression for "now
	// in UTC, ISO 8601 format". SQLite: `strftime('%Y-%m-%dT%H:%M:%fZ', 'now')`.
	// Postgres: `to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')`.
	//
	// Most code should NOT use this — pass time.Now().UTC().Format(time.RFC3339)
	// from Go as a parameter. Use this only when the server time can drift
	// and the DB authority is required (e.g., locking expiry).
	CurrentTimestampSQL() string

	// IgnoreConflictSQL returns the ON CONFLICT clause that skips inserts when
	// a row already exists. SQLite: `OR IGNORE` (goes after INSERT).
	// Postgres: `ON CONFLICT DO NOTHING` (goes at the end of the statement).
	//
	// Returns (prefixAfterInsert, suffixAfterValues).
	IgnoreConflictSQL() (prefixAfterInsert, suffixAfterValues string)
}
