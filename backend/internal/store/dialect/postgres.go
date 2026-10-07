package dialect

import (
	"fmt"
	"strings"
)

// Postgres is the Dialect implementation backing the pgx driver (used
// when forged is configured with a postgres:// DSN). Pairs with SQLite
// for portable SQL emission.
//
// All methods on Postgres are pure functions — same contract as SQLite.
// The zero value is usable; there's no per-connection state here.
//
// NOTE: forged still defaults to SQLite for the 30-200-person single-
// binary case. Postgres support is an opt-in for deployments that
// outgrow a single writer or need to consolidate onto an existing
// Postgres cluster. The store package's call sites that hardcode
// SQLite-specific syntax are being converted file-by-file; see
// migrations/postgres/ for the corresponding schema scripts.
type Postgres struct{}

// Compile-time check that Postgres satisfies Dialect.
var _ Dialect = Postgres{}

func (Postgres) Name() string { return "postgres" }

func (Postgres) Placeholder(n int) string {
	// Postgres uses $1, $2, ... (1-indexed).
	if n < 1 {
		// Defensive: callers should always pass n >= 1. Returning a
		// placeholder that pgx will fail to bind is better than a panic
		// because it surfaces the bug at parse time, with a SQL string
		// in the error message.
		return "$1"
	}
	return fmt.Sprintf("$%d", n)
}

func (Postgres) UpsertSQL(table string, insertCols, conflictCols, updateCols []string) string {
	if len(insertCols) == 0 {
		panic("dialect.Postgres.UpsertSQL: insertCols is empty")
	}

	// Postgres uses positional $1, $2, ... placeholders. The SQLite version
	// uses `?` and lets the driver autoconvert; here we emit $N explicitly
	// because pgx does NOT autoconvert `?` (that's a lib/pq behavior).
	placeholders := make([]string, len(insertCols))
	for i := range insertCols {
		placeholders[i] = fmt.Sprintf("$%d", i+1)
	}

	var b strings.Builder
	fmt.Fprintf(&b, "INSERT INTO %s (%s) VALUES (%s)",
		table,
		strings.Join(insertCols, ", "),
		strings.Join(placeholders, ", "),
	)

	if len(conflictCols) == 0 {
		return b.String()
	}

	fmt.Fprintf(&b, " ON CONFLICT(%s) DO ", strings.Join(conflictCols, ", "))
	if len(updateCols) == 0 {
		b.WriteString("NOTHING")
		return b.String()
	}

	updates := make([]string, len(updateCols))
	for i, c := range updateCols {
		// `excluded.<col>` is portable between SQLite and Postgres.
		updates[i] = fmt.Sprintf("%s = excluded.%s", c, c)
	}
	fmt.Fprintf(&b, "UPDATE SET %s", strings.Join(updates, ", "))
	return b.String()
}

func (Postgres) FullTextSearchSQL(table string, columns []string) string {
	// Postgres tsvector approach: per migration, the table must have a
	// generated `<table>_fts` tsvector column populated from the source
	// columns. Migration:
	//
	//   ALTER TABLE files ADD COLUMN fts tsvector
	//     GENERATED ALWAYS AS (
	//       to_tsvector('simple', coalesce(path, '') || ' ' || coalesce(content, ''))
	//     ) STORED;
	//   CREATE INDEX files_fts_idx ON files USING gin (fts);
	//
	// Search query (`?` placeholder is dialect-bound at call site by the
	// caller using Placeholder(1)):
	//
	//   WHERE fts @@ to_tsquery('simple', ?)
	//
	// `columns` is accepted for symmetry with SQLite but not used at
	// emission time — the tsvector column was built from those columns
	// at migration time.
	_ = columns
	return fmt.Sprintf("%s_fts @@ to_tsquery('simple', $1)", table)
}

func (Postgres) NormalizeSearchQuery(raw string) (string, error) {
	q := strings.TrimSpace(raw)
	if q == "" {
		return "", fmt.Errorf("empty search query")
	}
	// to_tsquery is strict: bareword tokens must be joined with & | !; raw
	// punctuation throws "syntax error in tsquery". Convert user-friendly
	// input ("foo bar baz") into AND-joined tokens, escape characters that
	// have meaning to tsquery, and drop tokens that become empty after
	// stripping.
	//
	// Reserved tsquery chars: & | ! ( ) :* '
	// Strategy: replace with whitespace, then split.
	replacer := strings.NewReplacer(
		"&", " ", "|", " ", "!", " ",
		"(", " ", ")", " ",
		":", " ", "*", " ",
		"'", " ", `"`, " ",
		";", " ", "\\", " ",
	)
	cleaned := replacer.Replace(q)
	tokens := strings.Fields(cleaned)
	if len(tokens) == 0 {
		return "", fmt.Errorf("query had no tokens after sanitization: %q", raw)
	}
	return strings.Join(tokens, " & "), nil
}

func (Postgres) CurrentTimestampSQL() string {
	// to_char produces a fixed-width string compatible with the SQLite
	// helper output (`2006-01-02T15:04:05.000Z`). Both render with
	// millisecond precision so cross-dialect TEXT-column comparisons stay
	// lexicographically meaningful (mirrors the nowUTC bug fix).
	return `to_char(NOW() AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.MS"Z"')`
}

func (Postgres) IgnoreConflictSQL() (prefixAfterInsert, suffixAfterValues string) {
	// Postgres only supports the ANSI form. SQLite supports both — we
	// emit ANSI for SQLite too, so the call site can be dialect-blind.
	return "", "ON CONFLICT DO NOTHING"
}
