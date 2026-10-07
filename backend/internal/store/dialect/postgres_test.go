package dialect

import (
	"strings"
	"testing"
)

// Unit tests for Postgres{} — they enforce the same shape contracts
// the SQLite tests do, so a call site can swap dialects without
// reading the spec sheet.

func TestPostgres_Name(t *testing.T) {
	if (Postgres{}).Name() != "postgres" {
		t.Errorf("Name: %q", (Postgres{}).Name())
	}
}

func TestPostgres_Placeholder(t *testing.T) {
	p := Postgres{}
	cases := []struct {
		n    int
		want string
	}{
		{1, "$1"}, {2, "$2"}, {10, "$10"}, {99, "$99"},
		{0, "$1"},   // defensive: 0 → $1
		{-1, "$1"},  // defensive: negative → $1
	}
	for _, c := range cases {
		if got := p.Placeholder(c.n); got != c.want {
			t.Errorf("Placeholder(%d) = %q, want %q", c.n, got, c.want)
		}
	}
}

func TestPostgres_UpsertSQL_NoConflict(t *testing.T) {
	got := (Postgres{}).UpsertSQL("users", []string{"id", "name"}, nil, nil)
	want := "INSERT INTO users (id, name) VALUES ($1, $2)"
	if got != want {
		t.Errorf("got:  %q\nwant: %q", got, want)
	}
}

func TestPostgres_UpsertSQL_OnConflictDoNothing(t *testing.T) {
	got := (Postgres{}).UpsertSQL("users", []string{"id", "name"}, []string{"id"}, nil)
	want := "INSERT INTO users (id, name) VALUES ($1, $2) ON CONFLICT(id) DO NOTHING"
	if got != want {
		t.Errorf("got:  %q\nwant: %q", got, want)
	}
}

func TestPostgres_UpsertSQL_OnConflictDoUpdate(t *testing.T) {
	got := (Postgres{}).UpsertSQL("users",
		[]string{"id", "name", "email"},
		[]string{"id"},
		[]string{"name", "email"})
	want := "INSERT INTO users (id, name, email) VALUES ($1, $2, $3) " +
		"ON CONFLICT(id) DO UPDATE SET name = excluded.name, email = excluded.email"
	if got != want {
		t.Errorf("got:  %q\nwant: %q", got, want)
	}
}

func TestPostgres_UpsertSQL_MultiColumnConflict(t *testing.T) {
	got := (Postgres{}).UpsertSQL("scheduled_runs",
		[]string{"repo_id", "expr", "last_at"},
		[]string{"repo_id", "expr"},
		[]string{"last_at"})
	if !strings.Contains(got, "ON CONFLICT(repo_id, expr)") {
		t.Errorf("missing multi-col conflict: %q", got)
	}
}

func TestPostgres_UpsertSQL_EmptyInsertColsPanics(t *testing.T) {
	defer func() {
		if recover() == nil {
			t.Error("UpsertSQL with empty insertCols should panic")
		}
	}()
	(Postgres{}).UpsertSQL("users", nil, nil, nil)
}

func TestPostgres_FullTextSearchSQL(t *testing.T) {
	got := (Postgres{}).FullTextSearchSQL("files", []string{"path", "content"})
	want := "files_fts @@ to_tsquery('simple', $1)"
	if got != want {
		t.Errorf("got:  %q\nwant: %q", got, want)
	}
}

func TestPostgres_NormalizeSearchQuery_HappyPath(t *testing.T) {
	got, err := (Postgres{}).NormalizeSearchQuery("foo bar baz")
	if err != nil {
		t.Fatalf("err: %v", err)
	}
	if got != "foo & bar & baz" {
		t.Errorf("got %q", got)
	}
}

func TestPostgres_NormalizeSearchQuery_Empty(t *testing.T) {
	if _, err := (Postgres{}).NormalizeSearchQuery(""); err == nil {
		t.Error("empty: expected error")
	}
	if _, err := (Postgres{}).NormalizeSearchQuery("   "); err == nil {
		t.Error("whitespace: expected error")
	}
}

func TestPostgres_NormalizeSearchQuery_StripsReservedChars(t *testing.T) {
	got, err := (Postgres{}).NormalizeSearchQuery("foo&bar|baz!quux")
	if err != nil {
		t.Fatalf("err: %v", err)
	}
	if got != "foo & bar & baz & quux" {
		t.Errorf("got %q", got)
	}
}

func TestPostgres_NormalizeSearchQuery_StripsQuotes(t *testing.T) {
	got, err := (Postgres{}).NormalizeSearchQuery(`"hello world"`)
	if err != nil {
		t.Fatalf("err: %v", err)
	}
	if got != "hello & world" {
		t.Errorf("got %q", got)
	}
}

func TestPostgres_NormalizeSearchQuery_AllReservedReturnsError(t *testing.T) {
	// Only reserved characters → no tokens left after sanitization.
	_, err := (Postgres{}).NormalizeSearchQuery("&|!()*':\"")
	if err == nil {
		t.Error("all-reserved input: expected error (no tokens)")
	}
}

func TestPostgres_NormalizeSearchQuery_PreservesUnicode(t *testing.T) {
	got, err := (Postgres{}).NormalizeSearchQuery("用户 名字")
	if err != nil {
		t.Fatalf("err: %v", err)
	}
	if got != "用户 & 名字" {
		t.Errorf("got %q", got)
	}
}

func TestPostgres_CurrentTimestampSQL(t *testing.T) {
	got := (Postgres{}).CurrentTimestampSQL()
	if !strings.Contains(got, "NOW()") || !strings.Contains(got, "UTC") {
		t.Errorf("got %q", got)
	}
	if !strings.Contains(got, "MS") {
		t.Errorf("must include millisecond precision: %q", got)
	}
}

func TestPostgres_IgnoreConflictSQL(t *testing.T) {
	prefix, suffix := (Postgres{}).IgnoreConflictSQL()
	if prefix != "" {
		t.Errorf("prefix: %q (want empty)", prefix)
	}
	if suffix != "ON CONFLICT DO NOTHING" {
		t.Errorf("suffix: %q", suffix)
	}
}

// ---------------- FromDSN ----------------

func TestFromDSN_Postgres(t *testing.T) {
	for _, dsn := range []string{
		"postgres://user:pass@host:5432/db",
		"postgresql://user:pass@host/db",
		"Postgres://user@host/db", // case-insensitive
	} {
		d, err := FromDSN(dsn)
		if err != nil {
			t.Errorf("%q: %v", dsn, err)
		}
		if d.Name() != "postgres" {
			t.Errorf("%q: got %q dialect", dsn, d.Name())
		}
	}
}

func TestFromDSN_SQLiteDefault(t *testing.T) {
	for _, dsn := range []string{
		"/tmp/forged.db",
		"file:/tmp/forged.db",
		"sqlite:///tmp/forged.db",
		":memory:",
		"forged.db",
	} {
		d, err := FromDSN(dsn)
		if err != nil {
			t.Errorf("%q: %v", dsn, err)
		}
		if d.Name() != "sqlite" {
			t.Errorf("%q: got %q dialect (want sqlite)", dsn, d.Name())
		}
	}
}

func TestFromDSN_EmptyErrors(t *testing.T) {
	for _, dsn := range []string{"", "   ", "\t"} {
		if _, err := FromDSN(dsn); err == nil {
			t.Errorf("%q: expected error", dsn)
		}
	}
}

func TestDriverName(t *testing.T) {
	if got := DriverName(Postgres{}); got != "pgx" {
		t.Errorf("Postgres → %q", got)
	}
	if got := DriverName(SQLite{}); got != "sqlite" {
		t.Errorf("SQLite → %q", got)
	}
}

// ---------------- cross-dialect contract parity ----------------

// Both dialects must produce the same shape from UpsertSQL — same
// table, conflict, and excluded.<col> idiom. Only the placeholders
// differ (? vs $N).
func TestUpsertSQL_ShapeParity(t *testing.T) {
	sqliteSQL := SQLite{}.UpsertSQL("users",
		[]string{"id", "name"}, []string{"id"}, []string{"name"})
	pgSQL := (Postgres{}).UpsertSQL("users",
		[]string{"id", "name"}, []string{"id"}, []string{"name"})

	// Strip placeholders for comparison.
	stripPlace := strings.NewReplacer("$1", "X", "$2", "X", "?", "X")
	if stripPlace.Replace(sqliteSQL) != stripPlace.Replace(pgSQL) {
		t.Errorf("dialect shapes diverged:\n  sqlite: %q\n  pg:     %q", sqliteSQL, pgSQL)
	}
}

func TestIgnoreConflictSQL_BothEmit_ON_CONFLICT_DO_NOTHING(t *testing.T) {
	_, sqliteSuffix := SQLite{}.IgnoreConflictSQL()
	_, pgSuffix := (Postgres{}).IgnoreConflictSQL()
	if sqliteSuffix != pgSuffix {
		t.Errorf("suffix divergence: sqlite=%q pg=%q", sqliteSuffix, pgSuffix)
	}
}
