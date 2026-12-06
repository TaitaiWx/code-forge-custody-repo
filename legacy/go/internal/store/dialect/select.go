package dialect

import (
	"fmt"
	"strings"
)

// FromDSN returns the Dialect that matches a forged DB DSN.
//
//   - "postgres://..." / "postgresql://..."  → Postgres{}
//   - everything else (file paths, "sqlite://", "file:") → SQLite{}
//
// We default to SQLite because that's the single-binary deployment
// model — operators who want Postgres must opt in via an explicit URI
// scheme. Returns an error only when the DSN is empty.
func FromDSN(dsn string) (Dialect, error) {
	if strings.TrimSpace(dsn) == "" {
		return nil, fmt.Errorf("empty DSN")
	}
	lower := strings.ToLower(dsn)
	if strings.HasPrefix(lower, "postgres://") || strings.HasPrefix(lower, "postgresql://") {
		return Postgres{}, nil
	}
	// Everything else falls back to SQLite — paths, file://, sqlite://,
	// :memory:, etc. This intentionally matches the existing modernc/
	// sqlite driver's input format so existing configs keep working.
	return SQLite{}, nil
}

// DriverName returns the database/sql driver registration name a Dialect
// expects. forged registers:
//   - "sqlite"   via modernc.org/sqlite
//   - "pgx"      via github.com/jackc/pgx/v5/stdlib (lazily, only when needed)
//
// Used by store.Open to pick the right sql.Open driver string.
func DriverName(d Dialect) string {
	switch d.(type) {
	case Postgres:
		return "pgx"
	default:
		return "sqlite"
	}
}
