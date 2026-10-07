package dialect

import "testing"

func TestRebindDollar(t *testing.T) {
	cases := []struct{ in, want string }{
		{"SELECT 1", "SELECT 1"},
		{"SELECT * FROM t WHERE a = ? AND b = ?", "SELECT * FROM t WHERE a = $1 AND b = $2"},
		{"SELECT '?' , ? FROM t", "SELECT '?' , $1 FROM t"},
		{"SELECT 'it''s?' , ?", "SELECT 'it''s?' , $1"},
		{`SELECT "odd?col" FROM t WHERE x = ?`, `SELECT "odd?col" FROM t WHERE x = $1`},
		{"-- why?\nSELECT ?", "-- why?\nSELECT $1"},
		{"/* why? */ SELECT ?", "/* why? */ SELECT $1"},
		{"SELECT $$a?b$$, ?", "SELECT $$a?b$$, $1"},
		{"SELECT $tag$a?b$tag$, ?", "SELECT $tag$a?b$tag$, $1"},
		{"INSERT INTO t VALUES (?,?,?,?,?,?,?,?,?,?,?)", "INSERT INTO t VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)"},
		{"SELECT 'unterminated ?", "SELECT 'unterminated ?"},
	}
	for _, c := range cases {
		if got := RebindDollar(c.in); got != c.want {
			t.Errorf("RebindDollar(%q)\n got  %q\n want %q", c.in, got, c.want)
		}
	}
}
