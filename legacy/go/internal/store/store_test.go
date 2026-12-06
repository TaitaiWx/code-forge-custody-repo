package store

import (
	"context"
	"path/filepath"
	"testing"
)

// newTestStore returns an open Store with all migrations applied: a copy of
// a once-per-process migrated SQLite template in a per-test temp dir, or a
// fresh, migrated Postgres schema when FORGED_TEST_POSTGRES_URL is set (see
// testdb_test.go).
func newTestStore(t *testing.T) *Store {
	t.Helper()
	if testPostgresURL() == "" {
		path := filepath.Join(t.TempDir(), "test.db")
		writeMigratedSQLite(t, path)
		st, err := Open(path)
		if err != nil {
			t.Fatalf("open: %v", err)
		}
		t.Cleanup(func() { st.Close() })
		return st
	}
	st, err := Open(testDSN(t))
	if err != nil {
		t.Fatalf("open: %v", err)
	}
	t.Cleanup(func() { st.Close() })
	pgDDLMu.Lock()
	err = st.Migrate(context.Background())
	pgDDLMu.Unlock()
	if err != nil {
		t.Fatalf("migrate: %v", err)
	}
	return st
}

func TestUserCRUD(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()

	id, err := st.CreateUser(ctx, "alice", "alice@example.com", "password1234", true)
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if id == 0 {
		t.Fatal("expected non-zero id")
	}
	u, err := st.GetUserByUsername(ctx, "alice")
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if u.Email != "alice@example.com" || !u.IsAdmin {
		t.Errorf("user mismatch: %+v", u)
	}
	if !VerifyPassword("password1234", u.PasswordHash) {
		t.Error("password should verify")
	}
	if VerifyPassword("wrong", u.PasswordHash) {
		t.Error("wrong password should not verify")
	}
}

func TestRepoCRUDAndPermissions(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	owner, _ := st.CreateUser(ctx, "owner", "o@x.com", "password1234", false)
	other, _ := st.CreateUser(ctx, "other", "x@x.com", "password1234", false)

	repoID, err := st.CreateRepo(ctx, owner, "myrepo", "desc", true)
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	repo, err := st.GetRepoByID(ctx, repoID)
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if repo.OwnerID != owner || repo.Name != "myrepo" || !repo.IsPrivate {
		t.Errorf("unexpected repo: %+v", repo)
	}

	// Owner can read & write; other cannot.
	if !st.CanRead(ctx, repo, owner, false) {
		t.Error("owner should read")
	}
	if !st.CanWrite(ctx, repo, owner, false) {
		t.Error("owner should write")
	}
	if st.CanRead(ctx, repo, other, false) {
		t.Error("other should NOT read private repo")
	}
	// Add as collaborator with write perm.
	if err := st.AddCollaborator(ctx, repoID, other, "write"); err != nil {
		t.Fatalf("add collab: %v", err)
	}
	if !st.CanRead(ctx, repo, other, false) {
		t.Error("collab should read")
	}
	if !st.CanWrite(ctx, repo, other, false) {
		t.Error("collab should write")
	}
}

func TestPRAndIssueCounters(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	// Two PRs: numbers should be 1, 2.
	pr1, err := st.CreatePR(ctx, rid, uid, "first", "", "feat", "main")
	if err != nil {
		t.Fatalf("pr1: %v", err)
	}
	pr2, _ := st.CreatePR(ctx, rid, uid, "second", "", "feat2", "main")
	if pr1.Number != 1 || pr2.Number != 2 {
		t.Errorf("expected PR numbers 1,2 got %d,%d", pr1.Number, pr2.Number)
	}

	// Issues: numbers also start at 1 (separate counter from PRs).
	i1, _ := st.CreateIssue(ctx, rid, uid, "bug", "")
	if i1.Number != 1 {
		t.Errorf("expected issue #1 got %d", i1.Number)
	}
}

func TestTokenAuth(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)

	plain, _, err := st.CreateToken(ctx, uid, "ci", "repo")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if len(plain) < 10 {
		t.Errorf("plaintext too short: %q", plain)
	}
	u, err := st.FindUserByToken(ctx, plain)
	if err != nil {
		t.Fatalf("find: %v", err)
	}
	if u.ID != uid {
		t.Errorf("wrong user")
	}
	if _, err := st.FindUserByToken(ctx, "forged_pat_garbage"); err == nil {
		t.Error("garbage token should fail")
	}
}

func TestBranchProtectionMatch(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	if _, err := st.CreateProtection(ctx, rid, "main", true, true, true); err != nil {
		t.Fatal(err)
	}
	if _, err := st.CreateProtection(ctx, rid, "release/*", true, true, true); err != nil {
		t.Fatal(err)
	}

	cases := []struct {
		branch string
		match  bool
	}{
		{"main", true},
		{"feature", false},
		{"release/v1", true},
		{"release/v2.0.0", true},
		{"hotfix", false},
	}
	for _, c := range cases {
		p, _ := st.MatchProtection(ctx, rid, c.branch)
		got := p != nil
		if got != c.match {
			t.Errorf("branch %q: want %v got %v", c.branch, c.match, got)
		}
	}
}

func TestSearchIndex(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", true)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	if err := st.IndexFile(ctx, rid, "main", "main.go", "package main\nfunc HelloForged() {}\n"); err != nil {
		t.Fatal(err)
	}
	if err := st.IndexFile(ctx, rid, "main", "README.md", "Project description"); err != nil {
		t.Fatal(err)
	}

	hits, err := st.SearchFiles(ctx, "HelloForged", uid, true, 10)
	if err != nil {
		t.Fatalf("search: %v", err)
	}
	if len(hits) != 1 || hits[0].Path != "main.go" {
		t.Errorf("unexpected hits: %+v", hits)
	}

	// Re-index overwrites the prior content for that path.
	if err := st.IndexFile(ctx, rid, "main", "main.go", "package main\n"); err != nil {
		t.Fatal(err)
	}
	hits, _ = st.SearchFiles(ctx, "HelloForged", uid, true, 10)
	if len(hits) != 0 {
		t.Errorf("after re-index, expected 0 hits, got %+v", hits)
	}
}

func TestStarsAndActivity(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	if st.IsStarred(ctx, uid, rid) {
		t.Error("not starred initially")
	}
	if err := st.Star(ctx, uid, rid); err != nil {
		t.Fatal(err)
	}
	if !st.IsStarred(ctx, uid, rid) {
		t.Error("should be starred after Star")
	}
	if st.StarCount(ctx, rid) != 1 {
		t.Errorf("want count=1")
	}
	st.RecordActivity(ctx, rid, uid, "test.event", map[string]any{"k": "v"})
	acts, err := st.ListRepoActivity(ctx, rid, 10)
	if err != nil {
		t.Fatal(err)
	}
	if len(acts) != 1 || acts[0].Kind != "test.event" {
		t.Errorf("unexpected activity: %+v", acts)
	}
}
