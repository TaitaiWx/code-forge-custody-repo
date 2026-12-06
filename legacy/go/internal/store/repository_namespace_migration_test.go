package store

import (
	"io/fs"
	"strings"
	"testing"
)

func seedSchemaBefore(t *testing.T, st *Store, version int) {
	t.Helper()
	ctx := t.Context()
	conn, err := st.DB().Conn(ctx)
	if err != nil {
		t.Fatal(err)
	}
	defer conn.Close()
	if _, err := conn.ExecContext(ctx, `CREATE TABLE schema_version (version INTEGER PRIMARY KEY)`); err != nil {
		t.Fatal(err)
	}
	for _, m := range listMigrations(t) {
		if m.v >= version {
			break
		}
		body, err := fs.ReadFile(migrationsFS, st.migrationsDir()+"/"+m.name)
		if err != nil {
			t.Fatal(err)
		}
		if err := applyMigration(ctx, conn, m.v, string(body)); err != nil {
			t.Fatalf("apply legacy migration %s: %v", m.name, err)
		}
	}
}

func TestMigration_RepositoryNamespaceUpgradeKeepsRelationships(t *testing.T) {
	st, _ := openTestDB(t)
	seedSchemaBefore(t, st, 40)
	ctx := t.Context()
	creator, err := st.CreateUser(ctx, "legacy-creator", "legacy@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	org, err := st.CreateOrg(ctx, "legacy-org", "", creator)
	if err != nil {
		t.Fatal(err)
	}
	repoID, err := st.CreateRepoInOrg(ctx, creator, org.ID, "project", "legacy description", true)
	if err != nil {
		t.Fatal(err)
	}
	issue, err := st.CreateIssue(ctx, repoID, creator, "Existing issue", "History")
	if err != nil {
		t.Fatal(err)
	}
	fork, err := st.CreateForkRow(ctx, repoID, creator, "legacy-fork", "", true, "main")
	if err != nil {
		t.Fatal(err)
	}
	last, err := st.CreateRepo(ctx, creator, "old-id", "", true)
	if err != nil {
		t.Fatal(err)
	}
	if err := st.DeleteRepo(ctx, last); err != nil {
		t.Fatal(err)
	}
	stamp := nowUTC()
	if _, err := st.DB().ExecContext(ctx, `UPDATE users SET deleted_at = ? WHERE id = ?`, stamp, creator); err != nil {
		t.Fatal(err)
	}
	if _, err := st.DB().ExecContext(ctx, `UPDATE repos SET deleted_at = ? WHERE id = ?`, stamp, repoID); err != nil {
		t.Fatal(err)
	}
	if err := st.Migrate(ctx); err != nil {
		t.Fatal(err)
	}
	if st.IsRepoDeleted(ctx, repoID) {
		t.Fatal("organization repository remained in its creator's trash")
	}
	got, err := st.GetIssue(ctx, repoID, issue.Number)
	if err != nil || got.ID != issue.ID || got.AuthorID != creator {
		t.Fatalf("existing issue = %+v %v", got, err)
	}
	gotFork, err := st.GetRepoByID(ctx, fork)
	if err != nil || gotFork.ParentID == nil || *gotFork.ParentID != repoID {
		t.Fatalf("fork parent = %+v %v", gotFork, err)
	}
	workspace, err := st.GetRepoWorkspace(ctx, repoID)
	if err != nil || workspace.OwnerID != org.ID {
		t.Fatalf("workspace = %+v %v", workspace, err)
	}
	newID, err := st.CreateRepo(ctx, creator, "PROJECT", "", true)
	if err != nil || newID <= last {
		t.Fatalf("new personal repo = %d %v, expected a repo ID after %d", newID, err, last)
	}
	if _, err := st.DB().ExecContext(ctx, `INSERT INTO repo_collaborators (repo_id,user_id,perm,created_at) VALUES (?,?,?,?)`, -1, creator, "read", stamp); err == nil {
		t.Fatal("foreign key checks were disabled after the upgrade")
	}
}

func TestMigration_RepositoryNamespaceConflictLeavesLegacyDataIntact(t *testing.T) {
	st, _ := openTestDB(t)
	seedSchemaBefore(t, st, 40)
	ctx := t.Context()
	owner, err := st.CreateUser(ctx, "legacy-owner", "legacy-owner@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	other, err := st.CreateUser(ctx, "legacy-other", "legacy-other@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	org, err := st.CreateOrg(ctx, "legacy-collisions", "", owner)
	if err != nil {
		t.Fatal(err)
	}
	for _, userID := range []int64{owner, other} {
		if _, err := st.CreateRepoInOrg(ctx, userID, org.ID, "duplicate", "", true); err != nil {
			t.Fatal(err)
		}
	}
	if err := st.Migrate(ctx); err == nil || !strings.Contains(err.Error(), `duplicate repository "duplicate" in namespace "legacy-collisions"`) {
		t.Fatalf("upgrade conflict = %v", err)
	}
	var version, repos int
	if err := st.DB().QueryRowContext(ctx, `SELECT MAX(version) FROM schema_version`).Scan(&version); err != nil || version != 39 {
		t.Fatalf("schema after failure = %d, %v", version, err)
	}
	if err := st.DB().QueryRowContext(ctx, `SELECT COUNT(*) FROM repos WHERE org_id = ?`, org.ID).Scan(&repos); err != nil || repos != 2 {
		t.Fatalf("repos after failure = %d, %v", repos, err)
	}
}

func TestMigration_ConcurrentPostgresStartup(t *testing.T) {
	if testPostgresURL() == "" {
		t.Skip("requires a PostgreSQL test instance")
	}
	pgDDLMu.Lock()
	defer pgDDLMu.Unlock()
	first, dsn := openTestDB(t)
	second, err := Open(dsn)
	if err != nil {
		t.Fatal(err)
	}
	defer second.Close()
	start := make(chan struct{})
	results := make(chan error, 2)
	for _, st := range []*Store{first, second} {
		go func() {
			<-start
			results <- st.Migrate(t.Context())
		}()
	}
	close(start)
	for range 2 {
		if err := <-results; err != nil {
			t.Errorf("concurrent migration failed: %v", err)
		}
	}
}
