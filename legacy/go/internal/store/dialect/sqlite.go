package dialect

import (
	"fmt"
	"strings"
)

// SQLite is the Dialect implementation backing the modernc.org/sqlite driver
// currently used by forged. It is the only implementation today; Postgres will
// land alongside this file as `postgres.go` when the SaaS deployment requires
// it.
//
// All methods on SQLite are pure functions of their arguments — no side
// effects, no I/O, safe to share across goroutines. The zero value is usable.
type SQLite struct{}

// Compile-time check that SQLite satisfies Dialect.
var _ Dialect = SQLite{}

func (SQLite) Name() string { return "sqlite" }

func (SQLite) Placeholder(_ int) string { return "?" }

func (SQLite) UpsertSQL(table string, insertCols, conflictCols, updateCols []string) string {
	if len(insertCols) == 0 {
		// A caller asking for an upsert with zero columns is a bug at the
		// call site, not something we can paper over with a default.
		panic("dialect.SQLite.UpsertSQL: insertCols is empty")
	}

	placeholders := make([]string, len(insertCols))
	for i := range insertCols {
		placeholders[i] = "?"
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
		// `excluded.<col>` is the SQLite (and Postgres) idiom for "the value
		// that would have been inserted". This is portable.
		updates[i] = fmt.Sprintf("%s = excluded.%s", c, c)
	}
	fmt.Fprintf(&b, "UPDATE SET %s", strings.Join(updates, ", "))
	return b.String()
}

func (SQLite) FullTextSearchSQL(table string, columns []string) string {
	// SQLite FTS5 contract: the migration must have created a `<table>_fts`
	// virtual table containing the same columns. The MATCH operator searches
	// across all indexed columns by default; for column-restricted search,
	// the caller should pass a query like "col1:term" — that's an FTS5-
	// specific feature and a strong hint that this code is dialect-locked.
	//
	// `columns` is accepted for parity with the (eventual) Postgres dialect,
	// where it picks which columns participate in the tsquery match; for
	// SQLite it is recorded but does not change the SQL we emit.
	_ = columns
	return fmt.Sprintf("rowid IN (SELECT rowid FROM %s_fts WHERE %s_fts MATCH ?)", table, table)
}

func (SQLite) NormalizeSearchQuery(raw string) (string, error) {
	q := strings.TrimSpace(raw)
	if q == "" {
		return "", fmt.Errorf("empty search query")
	}
	// FTS5 treats most punctuation as a token boundary, so naive user input
	// is safe to pass through. The one exception we MUST escape is a stray
	// double quote, which would otherwise start an unterminated phrase
	// literal and return zero rows for any string after it. Replace `"` with
	// a single space so multi-word phrases still tokenize sensibly.
	q = strings.ReplaceAll(q, `"`, " ")
	return q, nil
}

func (SQLite) CurrentTimestampSQL() string {
	// SQLite's strftime is the only widely-portable way to get a UTC ISO 8601
	// string with millisecond precision out of the engine. We avoid `datetime
	// ('now')` because it omits fractional seconds.
	return `strftime('%Y-%m-%dT%H:%M:%fZ', 'now')`
}

func (SQLite) IgnoreConflictSQL() (prefixAfterInsert, suffixAfterValues string) {
	// SQLite supports both:
	//   INSERT OR IGNORE INTO ... VALUES (...)           -- legacy syntax
	//   INSERT INTO ... VALUES (...) ON CONFLICT DO NOTHING  -- ANSI-style
	// We prefer the ANSI form because it ports to Postgres unchanged.
	return "", "ON CONFLICT DO NOTHING"
}
