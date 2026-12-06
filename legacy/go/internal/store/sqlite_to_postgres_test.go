package store

import (
	"bytes"
	"context"
	"crypto/sha256"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/sastreport"
)

func TestMigrateSQLiteToPostgresPreservesData(t *testing.T) {
	if testPostgresURL() == "" {
		t.Skip("requires a PostgreSQL test instance")
	}
	ctx := context.Background()
	source, sqlitePath := migrationSource(t)
	userID, err := source.CreateUser(ctx, "migration-user", "migration@example.test", "migration-test-123", true)
	if err != nil {
		t.Fatal(err)
	}
	deletedID, err := source.CreateUser(ctx, "deleted-user", "deleted@example.test", "migration-test-123", false)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := source.DB().ExecContext(ctx, `DELETE FROM users WHERE id = ?`, deletedID); err != nil {
		t.Fatal(err)
	}
	repoID, err := source.CreateRepo(ctx, userID, "migrated-repo", "migration fixture", true)
	if err != nil {
		t.Fatal(err)
	}
	if _, err := source.CreateIssue(ctx, repoID, userID, "Existing issue", "original metadata"); err != nil {
		t.Fatal(err)
	}
	user, err := source.GetActiveUserByID(ctx, userID)
	if err != nil {
		t.Fatal(err)
	}
	session, err := source.CreateSession(ctx, userID, "192.0.2.2", "browser")
	if err != nil {
		t.Fatal(err)
	}
	claim := SSOIdentityClaim{Provider: "oidc:fixture", Issuer: "https://identity.example.test", Subject: "fixture-subject", Email: user.Email}
	identity, err := source.BindSSOIdentity(ctx, userID, session.Token, CredentialVerificationDigest(user.PasswordHash, "", false), claim, nil)
	if err != nil {
		t.Fatal(err)
	}
	handle, err := source.EnsurePasskeyHandle(ctx, userID)
	if err != nil {
		t.Fatal(err)
	}
	passkey, err := source.CreatePasskey(ctx, Passkey{
		UserID: userID, RPID: "forge.example.test", Name: "Fixture key", CredentialID: "fixture-id", Credential: "{}",
	}, session.Token, CredentialVerificationDigest(user.PasswordHash, "", false))
	if err != nil {
		t.Fatal(err)
	}
	key := DeriveSecretKey("migration-fixture-internal-token")
	credential, err := EncryptSecret(key, "fixture-mirror-token")
	if err != nil {
		t.Fatal(err)
	}
	mirrorID, err := source.CreatePushMirror(ctx, &PushMirror{
		RepoID: repoID, URL: "https://mirror.example.test/repo.git", Username: "mirror-user", Credential: credential,
		Enabled: true, PruneDeleted: true,
	})
	if err != nil {
		t.Fatal(err)
	}
	const branch = "refs/heads/main"
	const objectID = "0123456789012345678901234567890123456789"
	if err := source.SavePushMirrorRefs(ctx, mirrorID, map[string]string{branch: objectID}); err != nil {
		t.Fatal(err)
	}
	group, err := source.CreateOrg(ctx, "migration-policies", "", userID)
	if err != nil {
		t.Fatal(err)
	}
	if err := source.SetGroupApprovalRule(ctx, group.ID, "release/stable", 2); err != nil {
		t.Fatal(err)
	}
	setting := MergeQueueSetting{Branch: "main", Workflow: ".forge/workflow.yaml", SASTScanJob: "static-scan"}
	if err := source.SetMergeQueue(ctx, repoID, setting); err != nil {
		t.Fatal(err)
	}
	pipeline, err := source.CreatePipeline(ctx, repoID, objectID, branch, setting.Workflow, "push")
	if err != nil {
		t.Fatal(err)
	}
	jobID, err := source.CreateJob(ctx, pipeline.ID, setting.SASTScanJob, "fixture")
	if err != nil {
		t.Fatal(err)
	}
	if err := source.UpdateJobStatus(ctx, jobID, "running", 0); err != nil {
		t.Fatal(err)
	}
	rawReport := []byte(`{"version":"1.187.0","paths":{"scanned":["fixture.go"]},"errors":[],"results":[]}`)
	report, err := sastreport.Parse(rawReport)
	if err != nil {
		t.Fatal(err)
	}
	if created, err := source.AddSASTReport(ctx, jobID, "", sha256.Sum256(rawReport), report); err != nil || !created {
		t.Fatalf("save SQLite static analysis report: %v", err)
	}
	if err := source.UpdateJobStatus(ctx, jobID, "success", 0); err != nil {
		t.Fatal(err)
	}
	vector := []byte{0, 1, 127, 255}
	if _, err := source.DB().ExecContext(ctx, `INSERT INTO code_embeddings (repo_id, file_path, sha256, dim, vector, updated_at)
		VALUES (?, 'README.md', 'example', 1, ?, ?)`, repoID, vector, nowUTC()); err != nil {
		t.Fatal(err)
	}
	if _, err := source.DB().ExecContext(ctx, `INSERT INTO file_index (repo_id, ref, path, content) VALUES (?, 'main', 'README.md', 'portable')`, repoID); err != nil {
		t.Fatal(err)
	}
	if err := source.IndexEntity(ctx, "repo", repoID, "migration-user/migrated-repo", ""); err != nil {
		t.Fatal(err)
	}
	if err := source.Close(); err != nil {
		t.Fatal(err)
	}
	before, err := os.ReadFile(sqlitePath)
	if err != nil {
		t.Fatal(err)
	}
	dsn := testDSN(t)
	result, err := MigrateSQLiteToPostgres(ctx, sqlitePath, dsn)
	if err != nil || result.Tables == 0 || result.Rows < 5 {
		t.Fatalf("migrate: %+v, %v", result, err)
	}
	pg, err := Open(dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = pg.Close() })
	gotRepo, err := pg.GetRepo(ctx, "migration-user", "migrated-repo")
	if err != nil || gotRepo.ID != repoID || gotRepo.OrgID != nil || !gotRepo.IsPrivate {
		t.Fatalf("repository or nullable organization changed: %+v, %v", gotRepo, err)
	}
	if migrated, err := pg.PasskeyHandle(ctx, userID); err != nil || !bytes.Equal(migrated, handle) {
		t.Fatalf("passkey user handle changed: %v", err)
	}
	migratedKey, err := pg.PasskeyByCredential(ctx, passkey.RPID, passkey.CredentialID)
	if err != nil || migratedKey.ID != passkey.ID || migratedKey.UserID != userID || migratedKey.Credential != passkey.Credential {
		t.Fatalf("passkey credential changed: %v", err)
	}
	if _, err := pg.CreatePasskeySession(ctx, userID, migratedKey.ID, "192.0.2.2", "browser", ""); err != nil {
		t.Fatalf("migrated passkey could not issue session: %v", err)
	}
	migratedIdentity, err := pg.ResolveSSOIdentity(ctx, claim, nil)
	if err != nil || migratedIdentity.ID != identity.ID || migratedIdentity.UserID != userID || migratedIdentity.Issuer != claim.Issuer {
		t.Fatalf("external account link changed during migration: %v", err)
	}
	alias := claim
	alias.Provider = "oidc:duplicate"
	alias.Email = "new@example.test"
	if _, err := pg.ResolveSSOIdentity(ctx, alias, nil); !errors.Is(err, ErrExternalIdentityUnavailable) {
		t.Fatalf("migrated identity could be provisioned under another alias: %v", err)
	}
	migratedMirror, err := pg.GetPushMirror(ctx, repoID, mirrorID)
	if err != nil || !migratedMirror.Enabled || !migratedMirror.PruneDeleted || migratedMirror.SyncedRefs[branch] != objectID {
		t.Fatalf("push mirror settings or reference history changed: %v", err)
	}
	if token, err := DecryptSecret(key, migratedMirror.Credential); err != nil || token != "fixture-mirror-token" {
		t.Fatal("push mirror credential could not be read after migration")
	}
	rules, err := pg.GroupApprovalRules(ctx, group.ID)
	if err != nil || len(rules) != 1 || rules[0].Branch != "release/stable" || rules[0].RequiredApprovals != 2 {
		t.Fatalf("organization approval rule changed: %+v, %v", rules, err)
	}
	migratedSetting, err := pg.GetMergeQueueSetting(ctx, repoID, setting.Branch)
	if err != nil || migratedSetting != setting {
		t.Fatalf("SAST merge queue settings changed: %+v, %v", migratedSetting, err)
	}
	migratedReport, err := pg.GetSASTReport(ctx, pipeline.ID, jobID)
	if err != nil || !migratedReport.Complete || migratedReport.ScannedFiles != 1 || migratedReport.Scanner != "Semgrep" {
		t.Fatalf("SAST report changed: %+v, %v", migratedReport, err)
	}
	if reason, err := pg.SASTScanGate(ctx, pipeline.ID, setting.SASTScanJob); err != nil || reason != "" {
		t.Fatalf("migrated SAST report failed the gate: %q, %v", reason, err)
	}
	var gotVector []byte
	if err := pg.DB().QueryRowContext(ctx, `SELECT vector FROM code_embeddings WHERE repo_id = ?`, repoID).Scan(&gotVector); err != nil || !bytes.Equal(gotVector, vector) {
		t.Fatalf("vector changed: %v, %v", gotVector, err)
	}
	var content string
	if err := pg.DB().QueryRowContext(ctx, `SELECT content FROM file_index WHERE repo_id = ? AND fts @@ to_tsquery('simple', 'portable')`, repoID).Scan(&content); err != nil || content != "portable" {
		t.Fatalf("search index was not rebuilt: %q, %v", content, err)
	}
	hits, err := pg.SearchEntities(ctx, "migrated-repo", userID, false, 10)
	if err != nil || len(hits) != 1 || hits[0].ID != repoID {
		t.Fatalf("repository-name search after migration = %v, %v", hits, err)
	}
	newID, err := pg.CreateUser(ctx, "after-cutover", "after@example.test", "migration-test-123", false)
	if err != nil || newID <= deletedID {
		t.Fatalf("identity high-water mark not preserved: new=%d deleted=%d, %v", newID, deletedID, err)
	}
	if _, err := MigrateSQLiteToPostgres(ctx, sqlitePath, dsn); err == nil || !strings.Contains(err.Error(), "empty") {
		t.Fatalf("expected refusal to overwrite an initialized PostgreSQL schema, got %v", err)
	}
	after, err := os.ReadFile(sqlitePath)
	if err != nil || !bytes.Equal(before, after) {
		t.Fatalf("the offline import changed its SQLite source: %v", err)
	}
}

func TestMigrateSQLiteToPostgresRollsBackUnmatchedSchema(t *testing.T) {
	if testPostgresURL() == "" {
		t.Skip("requires a PostgreSQL test instance")
	}
	ctx := context.Background()
	source, sqlitePath := migrationSource(t)
	if _, err := source.DB().ExecContext(ctx, `CREATE TABLE unexpected_source_data (id INTEGER)`); err != nil {
		t.Fatal(err)
	}
	dsn := testDSN(t)
	if _, err := MigrateSQLiteToPostgres(ctx, sqlitePath, dsn); err == nil || !strings.Contains(err.Error(), "unexpected_source_data") {
		t.Fatalf("expected unsupported table error, got %v", err)
	}
	pg, err := Open(dsn)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = pg.Close() })
	var count int
	if err := pg.DB().QueryRowContext(ctx, `SELECT count(*) FROM information_schema.tables WHERE table_schema = current_schema()`).Scan(&count); err != nil || count != 0 {
		t.Fatalf("aborted migration left %d tables: %v", count, err)
	}
	if _, err := source.DB().ExecContext(ctx, `DROP TABLE unexpected_source_data`); err != nil {
		t.Fatal(err)
	}
	if _, err := MigrateSQLiteToPostgres(ctx, sqlitePath, dsn); err != nil {
		t.Fatalf("an aborted import should be safely retryable: %v", err)
	}
}

func migrationSource(t *testing.T) (*Store, string) {
	t.Helper()
	path := filepath.Join(t.TempDir(), "forged.db")
	st, err := Open(path)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = st.Close() })
	if err := st.Migrate(context.Background()); err != nil {
		t.Fatal(fmt.Errorf("initialize SQLite source: %w", err))
	}
	return st, path
}
