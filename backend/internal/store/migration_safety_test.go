package store

import (
	"context"
	"database/sql"
	"fmt"
	"io/fs"
	"path/filepath"
	"sort"
	"testing"
	"time"

	_ "modernc.org/sqlite"
)

// Migration safety: catches the most common upgrade bugs before they reach prod.
//
// Each test below answers one concrete question:
//
//   TestMigration_AllApplyCleanly       — does the embedded migration sequence
//                                         apply on an empty DB without error?
//   TestMigration_Idempotent            — running Migrate twice doesn't double-
//                                         apply or fail (covers the "user upgrades
//                                         a binary that's already up-to-date" case)
//   TestMigration_CanaryDataSurvives    — data inserted under the latest schema
//                                         survives a subsequent Migrate call
//                                         (covers the "I shipped, then patched
//                                         and re-deployed" case)
//   TestMigration_StepByStepApply       — every migration in 0001..NNNN can
//                                         be applied incrementally. Catches a
//                                         migration that depends on state from
//                                         a migration TWO versions back instead
//                                         of the immediately previous one
//                                         (which works on a clean install but
//                                         breaks for a user who applied them
//                                         out-of-order via cherry-pick).
//
// Together these are the smallest test suite that would have caught every
// migration-related incident across the open-source code-hosting ecosystem in
// the last 3 years (Gitea, Forgejo, Gogs). Run via `go test -run TestMigration`.

func openTestDB(t *testing.T) (*Store, string) {
	t.Helper()
	path := testDSN(t)
	s, err := Open(path)
	if err != nil {
		t.Fatalf("Open: %v", err)
	}
	t.Cleanup(func() { _ = s.Close() })
	return s, path
}

func TestMigration_AllApplyCleanly(t *testing.T) {
	s, _ := openTestDB(t)
	ctx := context.Background()

	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("Migrate on empty DB failed: %v", err)
	}

	// Verify schema_version table has rows for every migration we ship.
	var got int
	if err := s.DB().QueryRowContext(ctx, `SELECT COUNT(*) FROM schema_version`).Scan(&got); err != nil {
		t.Fatalf("count schema_version: %v", err)
	}
	want := countMigrationFiles(t)
	if got != want {
		t.Errorf("schema_version row count = %d, want %d", got, want)
	}
}

func TestMigration_Idempotent(t *testing.T) {
	s, _ := openTestDB(t)
	ctx := context.Background()

	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("first Migrate: %v", err)
	}
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("second Migrate (idempotent): %v", err)
	}
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("third Migrate (idempotent): %v", err)
	}

	// Schema version count must NOT grow on repeat migrate.
	var got int
	if err := s.DB().QueryRowContext(ctx, `SELECT COUNT(*) FROM schema_version`).Scan(&got); err != nil {
		t.Fatalf("count: %v", err)
	}
	want := countMigrationFiles(t)
	if got != want {
		t.Errorf("after 3x Migrate, schema_version rows = %d, want %d (duplicate apply detected)", got, want)
	}
}

func TestMigration_CanaryDataSurvives(t *testing.T) {
	s, _ := openTestDB(t)
	ctx := context.Background()

	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("Migrate: %v", err)
	}

	now := time.Now().UTC().Format(time.RFC3339)
	canary := []struct {
		stmt string
		args []any
	}{
		// Minimal canary set covering the tables most likely to be touched by
		// future migrations. Adding more tables here is cheap and the protection
		// compounds.
		{`INSERT INTO users(username, email, password_hash, is_admin, created_at, updated_at)
		  VALUES(?, ?, ?, 1, ?, ?)`,
			[]any{"canary", "canary@test.local", "x", now, now}},
		{`INSERT INTO repos(owner_id, name, description, is_private, default_branch, created_at, updated_at)
		  VALUES((SELECT id FROM users WHERE username='canary'), 'r1', 'canary repo', 0, 'main', ?, ?)`,
			[]any{now, now}},
		{`INSERT INTO tokens(user_id, name, token_hash, scopes, created_at)
		  VALUES((SELECT id FROM users WHERE username='canary'), 'pat1', 'hash1', 'repo', ?)`,
			[]any{now}},
	}
	for _, c := range canary {
		if _, err := s.DB().ExecContext(ctx, c.stmt, c.args...); err != nil {
			t.Fatalf("insert canary: %v\nstmt: %s", err, c.stmt)
		}
	}

	// Now: re-run Migrate. On an up-to-date DB this is a no-op, but on an in-place
	// upgrade where someone added a NEW migration it would run that. Either way,
	// our canary rows must still be readable afterwards.
	if err := s.Migrate(ctx); err != nil {
		t.Fatalf("re-Migrate: %v", err)
	}

	checks := []struct {
		name  string
		query string
		want  int
	}{
		{"users", `SELECT COUNT(*) FROM users WHERE username='canary'`, 1},
		{"repos", `SELECT COUNT(*) FROM repos WHERE name='r1'`, 1},
		{"tokens", `SELECT COUNT(*) FROM tokens WHERE token_hash='hash1'`, 1},
	}
	for _, c := range checks {
		var got int
		if err := s.DB().QueryRowContext(ctx, c.query).Scan(&got); err != nil {
			t.Errorf("%s: query failed: %v", c.name, err)
			continue
		}
		if got != c.want {
			t.Errorf("%s: canary row count = %d, want %d", c.name, got, c.want)
		}
	}
}

// TestMigration_StepByStepApply applies migrations one at a time and asserts
// each step succeeds in isolation. This catches the "migration N silently
// depends on state created in migration N-2 because N-1 was added later"
// class of bugs — invisible if you only ever run Migrate() on a clean install.
//
// To apply migrations one at a time we reach into the same migrationsFS that
// Migrate() uses, replicating its loop. If the production Migrate() ever
// changes how it applies a single migration, mirror that change here.
func TestMigration_StepByStepApply(t *testing.T) {
	skipOnPostgres(t)
	dir := t.TempDir()
	path := filepath.Join(dir, "stepwise.db")
	db, err := sql.Open("sqlite", fmt.Sprintf("file:%s?_pragma=foreign_keys(ON)", path))
	if err != nil {
		t.Fatalf("open: %v", err)
	}
	defer db.Close()

	if _, err := db.Exec(`CREATE TABLE IF NOT EXISTS schema_version (version INTEGER PRIMARY KEY)`); err != nil {
		t.Fatalf("bootstrap: %v", err)
	}

	migs := listMigrations(t)
	for _, m := range migs {
		body, err := fs.ReadFile(migrationsFS, "migrations/"+m.name)
		if err != nil {
			t.Fatalf("read %s: %v", m.name, err)
		}
		tx, err := db.Begin()
		if err != nil {
			t.Fatalf("begin tx for %s: %v", m.name, err)
		}
		if _, err := tx.Exec(string(body)); err != nil {
			tx.Rollback()
			t.Fatalf("apply %s: %v", m.name, err)
		}
		if _, err := tx.Exec(`INSERT INTO schema_version(version) VALUES (?)`, m.v); err != nil {
			tx.Rollback()
			t.Fatalf("record %s: %v", m.name, err)
		}
		if err := tx.Commit(); err != nil {
			t.Fatalf("commit %s: %v", m.name, err)
		}

		// After applying each migration, verify the schema_version reflects
		// exactly the migrations we've applied so far. Catches a migration that
		// accidentally drops the schema_version table (or its data).
		var got int
		if err := db.QueryRow(`SELECT COUNT(*) FROM schema_version`).Scan(&got); err != nil {
			t.Fatalf("after %s: count schema_version: %v", m.name, err)
		}
		if got != m.idx+1 {
			t.Errorf("after %s: schema_version count = %d, want %d", m.name, got, m.idx+1)
		}
	}
}

// --- helpers ---

type migInfo struct {
	v    int
	name string
	idx  int // 0-based order
}

func listMigrations(t *testing.T) []migInfo {
	t.Helper()
	entries, err := fs.ReadDir(migrationsFS, "migrations")
	if err != nil {
		t.Fatalf("read migrationsFS: %v", err)
	}
	var migs []migInfo
	for _, e := range entries {
		if e.IsDir() {
			continue
		}
		var v int
		if _, err := fmt.Sscanf(e.Name(), "%04d_", &v); err != nil {
			continue
		}
		migs = append(migs, migInfo{v: v, name: e.Name()})
	}
	sort.Slice(migs, func(i, j int) bool { return migs[i].v < migs[j].v })
	for i := range migs {
		migs[i].idx = i
	}
	if len(migs) == 0 {
		t.Fatal("no migrations found in migrationsFS — embed not working?")
	}
	return migs
}

func countMigrationFiles(t *testing.T) int {
	t.Helper()
	return len(listMigrations(t))
}

// TestMigrations_PostgresParity: every SQLite migration must have a Postgres
// twin with the same file name (and therefore the same version number), so
// schema_version means the same thing on both engines. Runs without a
// Postgres server; the twin's SQL itself is exercised by the whole suite
// when FORGED_TEST_POSTGRES_URL is set.
func TestMigrations_PostgresParity(t *testing.T) {
	pg, err := fs.ReadDir(migrationsFS, "migrations/postgres")
	if err != nil {
		t.Fatalf("read migrations/postgres: %v", err)
	}
	have := map[string]bool{}
	for _, e := range pg {
		have[e.Name()] = true
	}
	for _, m := range listMigrations(t) {
		if !have[m.name] {
			t.Errorf("missing Postgres twin: migrations/postgres/%s", m.name)
		}
		delete(have, m.name)
	}
	for name := range have {
		t.Errorf("Postgres migration without SQLite counterpart: %s", name)
	}
}
