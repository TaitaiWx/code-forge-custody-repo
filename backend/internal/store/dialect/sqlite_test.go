package dialect

import (
	"strings"
	"testing"
)

func TestSQLite_Name(t *testing.T) {
	if got := (SQLite{}).Name(); got != "sqlite" {
		t.Errorf("Name() = %q, want %q", got, "sqlite")
	}
}

func TestSQLite_Placeholder(t *testing.T) {
	d := SQLite{}
	for n := 1; n <= 5; n++ {
		if got := d.Placeholder(n); got != "?" {
			t.Errorf("Placeholder(%d) = %q, want %q", n, got, "?")
		}
	}
}

func TestSQLite_UpsertSQL(t *testing.T) {
	d := SQLite{}

	tests := []struct {
		name     string
		table    string
		insert   []string
		conflict []string
		update   []string
		want     string
	}{
		{
			name:     "plain insert (no conflict target)",
			table:    "repos",
			insert:   []string{"owner_id", "name"},
			conflict: nil,
			update:   nil,
			want:     "INSERT INTO repos (owner_id, name) VALUES (?, ?)",
		},
		{
			name:     "insert or ignore via DO NOTHING",
			table:    "repo_topics",
			insert:   []string{"repo_id", "topic"},
			conflict: []string{"repo_id", "topic"},
			update:   nil,
			want:     "INSERT INTO repo_topics (repo_id, topic) VALUES (?, ?) ON CONFLICT(repo_id, topic) DO NOTHING",
		},
		{
			name:     "upsert with partial update set",
			table:    "users",
			insert:   []string{"username", "email", "updated_at"},
			conflict: []string{"username"},
			update:   []string{"email", "updated_at"},
			want:     "INSERT INTO users (username, email, updated_at) VALUES (?, ?, ?) ON CONFLICT(username) DO UPDATE SET email = excluded.email, updated_at = excluded.updated_at",
		},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			got := d.UpsertSQL(tt.table, tt.insert, tt.conflict, tt.update)
			if got != tt.want {
				t.Errorf("UpsertSQL mismatch:\n got:  %s\n want: %s", got, tt.want)
			}
		})
	}
}

func TestSQLite_UpsertSQL_PanicsOnEmptyInsertCols(t *testing.T) {
	defer func() {
		if r := recover(); r == nil {
			t.Error("expected panic, got none")
		}
	}()
	(SQLite{}).UpsertSQL("t", nil, nil, nil)
}

func TestSQLite_FullTextSearchSQL(t *testing.T) {
	got := (SQLite{}).FullTextSearchSQL("issues", []string{"title", "body"})
	want := "rowid IN (SELECT rowid FROM issues_fts WHERE issues_fts MATCH ?)"
	if got != want {
		t.Errorf("\n got:  %s\n want: %s", got, want)
	}
}

func TestSQLite_NormalizeSearchQuery(t *testing.T) {
	d := SQLite{}

	tests := []struct {
		name    string
		in      string
		want    string
		wantErr bool
	}{
		{"happy path single word", "hello", "hello", false},
		{"happy path multi word", "foo bar baz", "foo bar baz", false},
		{"trim surrounding space", "  hello  ", "hello", false},
		{"reject empty", "", "", true},
		{"reject whitespace-only", "   \t  ", "", true},
		{"strip double quotes", `say "hello" world`, "say  hello  world", false},
	}

	for _, tt := range tests {
		t.Run(tt.name, func(t *testing.T) {
			got, err := d.NormalizeSearchQuery(tt.in)
			if (err != nil) != tt.wantErr {
				t.Errorf("err = %v, wantErr = %v", err, tt.wantErr)
				return
			}
			if got != tt.want {
				t.Errorf("got %q, want %q", got, tt.want)
			}
		})
	}
}

func TestSQLite_CurrentTimestampSQL(t *testing.T) {
	got := (SQLite{}).CurrentTimestampSQL()
	// We just assert the expression mentions strftime and Z — exact format
	// is engine-specific and asserted by integration tests, not here.
	if !strings.Contains(got, "strftime") || !strings.Contains(got, "Z") {
		t.Errorf("CurrentTimestampSQL() = %q, expected to contain strftime + Z", got)
	}
}

func TestSQLite_IgnoreConflictSQL(t *testing.T) {
	pre, suf := (SQLite{}).IgnoreConflictSQL()
	if pre != "" {
		t.Errorf("prefix should be empty (we prefer ANSI ON CONFLICT form), got %q", pre)
	}
	if !strings.Contains(suf, "ON CONFLICT") || !strings.Contains(suf, "DO NOTHING") {
		t.Errorf("suffix should be `ON CONFLICT DO NOTHING`, got %q", suf)
	}
}
