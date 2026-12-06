package store

import (
	"context"
	"crypto/ed25519"
	"crypto/rand"
	"fmt"
	"sync"
	"testing"
	"time"

	"golang.org/x/crypto/ssh"
)

// TestPortability_Smoke drives every store method that has no dedicated
// test through at least one round trip. On SQLite it is a cheap smoke test;
// with FORGED_TEST_POSTGRES_URL set it is what proves the remaining SQL
// (GROUP BY strictness, parameter typing, aggregate result types, ...) is
// accepted by Postgres too. Assertions are deliberately light: the point is
// "the statement parses, binds and scans on this engine".
func TestPortability_Smoke(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	must := func(what string, err error) {
		t.Helper()
		if err != nil {
			t.Fatalf("%s: %v", what, err)
		}
	}

	uid, err := st.CreateUser(ctx, "Owner", "owner@example.com", "password1234", true)
	must("CreateUser", err)
	other, err := st.CreateUser(ctx, "other", "other@example.com", "password1234", false)
	must("CreateUser other", err)
	rid, err := st.CreateRepo(ctx, uid, "proj", "desc", false)
	must("CreateRepo", err)

	// --- users / case-insensitivity (COLLATE NOCASE on SQLite, CITEXT on PG)
	if u, err := st.GetUserByUsername(ctx, "owner"); err != nil || u.ID != uid {
		t.Fatalf("case-insensitive username lookup: %v %+v", err, u)
	}

	// --- repos
	_, err = st.ListReposByOwner(ctx, uid)
	must("ListReposByOwner", err)
	must("UpdateRepo", st.UpdateRepo(ctx, rid, "new desc", true, "main"))
	forkID, err := st.CreateForkRow(ctx, rid, other, "proj-fork", "", false, "main")
	must("CreateForkRow", err)
	forks, err := st.ListForksOfRepo(ctx, rid)
	must("ListForksOfRepo", err)
	if len(forks) != 1 || forks[0].ID != forkID {
		t.Errorf("ListForksOfRepo: %+v", forks)
	}
	repo, err := st.GetRepoByID(ctx, rid)
	must("GetRepoByID", err)
	_ = st.CanAdminRepoCtx(ctx, repo, other, false)

	// --- collaborators
	must("AddCollaborator", st.AddCollaborator(ctx, rid, other, "write"))
	collabs, err := st.ListCollaborators(ctx, rid)
	must("ListCollaborators", err)
	if len(collabs) != 1 {
		t.Errorf("ListCollaborators: %d", len(collabs))
	}
	must("RemoveCollaborator", st.RemoveCollaborator(ctx, rid, other))

	// --- orgs
	org, err := st.CreateOrg(ctx, "Acme", "", uid)
	must("CreateOrg", err)
	must("AddOrgMember", st.AddOrgMember(ctx, org.ID, other, "member"))
	orgRepo, err := st.CreateRepoInOrg(ctx, uid, org.ID, "orgrepo", "", false)
	must("CreateRepoInOrg", err)
	_, err = st.ListReposByOrg(ctx, org.ID)
	must("ListReposByOrg", err)
	must("RemoveOrgMember", st.RemoveOrgMember(ctx, org.ID, other))

	// --- ssh keys
	pub, _, err := ed25519.GenerateKey(rand.Reader)
	must("GenerateKey", err)
	sshPub, err := ssh.NewPublicKey(pub)
	must("NewPublicKey", err)
	keyID, err := st.AddSSHKey(ctx, uid, "laptop", string(ssh.MarshalAuthorizedKey(sshPub)))
	must("AddSSHKey", err)
	keys, err := st.ListSSHKeysForUser(ctx, uid)
	must("ListSSHKeysForUser", err)
	if len(keys) != 1 {
		t.Fatalf("ListSSHKeysForUser: %d", len(keys))
	}
	_, _, err = st.FindUserByFingerprint(ctx, keys[0].Fingerprint)
	must("FindUserByFingerprint", err)
	must("DeleteSSHKey", st.DeleteSSHKey(ctx, uid, keyID))

	// --- tokens
	_, tok, err := st.CreateToken(ctx, uid, "ci", "repo")
	must("CreateToken", err)
	_, err = st.ListTokens(ctx, uid)
	must("ListTokens", err)
	must("DeleteToken", st.DeleteToken(ctx, uid, tok.ID))

	// --- notification prefs (bool <-> 0/1 round trip)
	p := DefaultNotifPrefs(uid)
	p.PRComment = false
	must("SetNotifPrefs", st.SetNotifPrefs(ctx, p))
	got, err := st.GetNotifPrefs(ctx, uid)
	must("GetNotifPrefs", err)
	if got.PRComment || !got.PRMerged {
		t.Errorf("notif prefs round trip: %+v", got)
	}
	_ = st.AllowsNotification(ctx, uid, "pr_comment")

	// --- PRs / reviews
	pr, err := st.CreatePRDraft(ctx, rid, uid, "t", "d", "feat", "main", true)
	must("CreatePRDraft", err)
	must("SetPRDraft", st.SetPRDraft(ctx, pr.ID, false))
	_, err = st.ListPRReviews(ctx, pr.ID)
	must("ListPRReviews", err)

	// --- issue boards
	board, err := st.CreateIssueBoard(ctx, rid, "Board", "")
	must("CreateIssueBoard", err)
	_, err = st.GetIssueBoard(ctx, board.ID)
	must("GetIssueBoard", err)
	col, err := st.CreateBoardColumn(ctx, board.ID, "Todo", nil, "", 0)
	must("CreateBoardColumn", err)
	_, err = st.ListBoardColumns(ctx, board.ID)
	must("ListBoardColumns", err)
	must("DeleteBoardColumn", st.DeleteBoardColumn(ctx, board.ID, col.ID))

	// --- pipelines / artifacts / logs
	pipe, err := st.CreatePipeline(ctx, rid, "abc", "refs/heads/main", "ci.yml", "push")
	must("CreatePipeline", err)
	jobID, err := st.CreateJob(ctx, pipe.ID, "build", "alpine")
	must("CreateJob", err)
	must("AppendJobLog", st.AppendJobLog(ctx, jobID, 1, "stdout", "hello"))
	artID, err := st.AddArtifact(ctx, pipe.ID, jobID, "out.tgz", "/tmp/x", 10)
	must("AddArtifact", err)
	_, err = st.GetArtifact(ctx, artID)
	must("GetArtifact", err)
	future := time.Now().Add(time.Hour)
	_, err = st.ListOldArtifacts(ctx, future)
	must("ListOldArtifacts", err)
	must("DeleteArtifactByID", st.DeleteArtifactByID(ctx, artID))
	_, err = st.PruneJobLogs(ctx, future)
	must("PruneJobLogs", err)

	// --- environments / deployments
	env, err := st.UpsertEnvironment(ctx, Environment{RepoID: rid, Name: "prod", RequireApproval: true})
	must("UpsertEnvironment", err)
	env2, err := st.UpsertEnvironment(ctx, Environment{RepoID: rid, Name: "prod", URL: "https://x"})
	must("UpsertEnvironment (update)", err)
	if env2.ID != env.ID {
		t.Errorf("upsert returned a different id: %d vs %d", env2.ID, env.ID)
	}
	_, err = st.GetEnvironment(ctx, rid, "prod")
	must("GetEnvironment", err)
	_, err = st.ListEnvironments(ctx, rid)
	must("ListEnvironments", err)
	dep, err := st.CreateDeployment(ctx, Deployment{RepoID: rid, EnvironmentID: env.ID, EnvironmentName: "prod",
		CommitSHA: "abc", State: "pending", PipelineID: pipe.ID, TriggeredBy: uid})
	must("CreateDeployment", err)
	_, err = st.GetDeployment(ctx, dep.ID)
	must("GetDeployment", err)
	_, err = st.ListDeployments(ctx, rid, "prod", 10)
	must("ListDeployments", err)
	_, err = st.ListDeploymentsByPipeline(ctx, pipe.ID)
	must("ListDeploymentsByPipeline", err)
	must("ApproveDeployment", st.ApproveDeployment(ctx, rid, dep.ID, uid, "Owner"))
	must("UpdateDeploymentState", st.UpdateDeploymentState(ctx, dep.ID, "success", "https://log"))
	dep2, err := st.CreateDeployment(ctx, Deployment{RepoID: rid, EnvironmentID: env.ID, EnvironmentName: "prod", CommitSHA: "def", State: "pending"})
	must("CreateDeployment 2", err)
	must("RejectDeployment", st.RejectDeployment(ctx, rid, dep2.ID, uid, "Owner"))
	latest, err := st.LatestDeploymentByEnv(ctx, rid)
	must("LatestDeploymentByEnv", err)
	if latest["prod"] == nil || latest["prod"].ID != dep2.ID {
		t.Errorf("LatestDeploymentByEnv: %+v", latest)
	}
	must("DeleteEnvironment", st.DeleteEnvironment(ctx, env.ID))

	// --- alerts
	alertID, err := st.UpsertAlert(ctx, Alert{Name: "q", Metric: "ci_queue_depth", Op: ">", Threshold: 1.5, WebhookURL: "https://example.com/a", Transformer: "raw", Enabled: true})
	must("UpsertAlert", err)
	must("UpdateAlertEvaluation", st.UpdateAlertEvaluation(ctx, alertID, 2.5, "firing"))
	a, err := st.GetAlert(ctx, alertID)
	must("GetAlert", err)
	if a.LastValue != 2.5 || a.State != "firing" {
		t.Errorf("alert: %+v", a)
	}

	// --- CI cache, LFS, blobs
	c, err := st.CreateCache(ctx, CIBlobCache{RepoID: rid, CacheKey: "k", VersionHash: "v", BlobPath: "p", BlobSize: 5, SHA256: "s"})
	must("CreateCache", err)
	n, err := st.SumCacheBytes(ctx, rid)
	must("SumCacheBytes", err)
	if n != 5 {
		t.Errorf("SumCacheBytes = %d", n)
	}
	must("DeleteCache", st.DeleteCache(ctx, c.ID))
	_, err = st.PutLFSObject(ctx, rid, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa", 7, "lfs/x")
	must("PutLFSObject", err)
	st.TouchLFSObject(ctx, rid, "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
	if n, err := st.SumLFSBytes(ctx, rid); err != nil || n != 7 {
		t.Errorf("SumLFSBytes = %d, %v", n, err)
	}
	must("UpsertBlob", st.UpsertBlob(ctx, "sha256:aa", 3, "application/octet-stream"))
	_, err = st.AllBlobs(ctx)
	must("AllBlobs", err)
	_, err = st.FindOrphanedBlobs(ctx)
	must("FindOrphanedBlobs", err)
	must("DeleteBlob", st.DeleteBlob(ctx, "sha256:aa"))

	// --- releases
	rel, err := st.CreateRelease(ctx, rid, uid, "v1", "v1", "", false, false)
	must("CreateRelease", err)
	must("UpdateRelease", st.UpdateRelease(ctx, rel.ID, "v1.0", "notes", false, true))
	_, err = st.GetReleaseByTag(ctx, rid, "v1")
	must("GetReleaseByTag", err)
	assetID, err := st.AddReleaseAsset(ctx, rel.ID, "a.zip", "application/zip", "/tmp/a", 3)
	must("AddReleaseAsset", err)
	_, err = st.ListReleaseAssets(ctx, rel.ID)
	must("ListReleaseAssets", err)
	st.IncrementAssetDownload(ctx, assetID)
	_, err = st.GetReleaseAsset(ctx, assetID)
	must("GetReleaseAsset", err)
	must("DeleteRelease", st.DeleteRelease(ctx, rid, rel.ID))

	// --- webhooks / imports / stats
	hookID, err := st.CreateWebhook(ctx, rid, "https://example.com/h", "s", "push", "raw")
	must("CreateWebhook", err)
	_, err = st.LookupWebhook(ctx, hookID)
	must("LookupWebhook", err)
	_, err = st.EnqueueWebhookDelivery(ctx, hookID, rid, "push", "{}")
	must("EnqueueWebhookDelivery", err)
	_, _, err = st.WebhookDeliveryStats(ctx)
	must("WebhookDeliveryStats", err)
	_, err = st.CreateImport(ctx, uid, "https://example.com/r.git")
	must("CreateImport", err)
	_, err = st.ListImports(ctx, uid, 10)
	must("ListImports", err)
	_, err = st.ActiveImportCount(ctx)
	must("ActiveImportCount", err)

	// --- activity / audit / social
	st.RecordActivity(ctx, rid, uid, "push", map[string]any{"n": 1})
	_, err = st.ListUserActivity(ctx, uid, uid, false, 10)
	must("ListUserActivity", err)
	since := time.Now().Add(-time.Hour)
	_, err = st.ExportActivity(ctx, &since)
	must("ExportActivity", err)
	st.RecordAudit(ctx, AuditEvent{ActorID: uid, ActorName: "Owner", Action: "x", TargetType: "repo", TargetID: rid})
	_, err = st.PruneAudit(ctx, future)
	must("PruneAudit", err)
	must("Star", st.Star(ctx, other, rid))
	_, err = st.ListStarredRepos(ctx, other)
	must("ListStarredRepos", err)

	// --- GPG + commit signatures (bool round trip, LIKE)
	_, err = st.AddGPGKey(ctx, uid, "ABCDEF01", "0123456789ABCDEF01", "pub", "owner@example.com")
	must("AddGPGKey", err)
	if _, err := st.FindGPGKeyByID(ctx, "abcdef01"); err != nil {
		t.Errorf("FindGPGKeyByID (suffix, case-insensitive): %v", err)
	}
	must("PutCommitSignature", st.PutCommitSignature(ctx, rid, "abc", true, "Owner", "gpg"))
	must("PutCommitSignature (upsert)", st.PutCommitSignature(ctx, rid, "abc", true, "Owner", "gpg"))
	sig, err := st.GetCommitSignature(ctx, rid, "abc")
	must("GetCommitSignature", err)
	if !sig.Verified {
		t.Errorf("commit signature not verified: %+v", sig)
	}

	// --- scheduled runs
	at := time.Now().UTC().Truncate(time.Second)
	must("UpsertScheduledRunLastAt", st.UpsertScheduledRunLastAt(ctx, rid, "@hourly", at))
	must("UpsertScheduledRunLastAt (update)", st.UpsertScheduledRunLastAt(ctx, rid, "@hourly", at))
	if last, err := st.GetScheduledRunLastAt(ctx, rid, "@hourly"); err != nil || !last.Equal(at) {
		t.Errorf("GetScheduledRunLastAt = %v, %v (want %v)", last, err, at)
	}

	// --- storage / health jobs
	jid, err := st.StartStorageJob(ctx, "gc")
	must("StartStorageJob", err)
	_ = jid
	_, err = st.ListStorageJobs(ctx, 10)
	must("ListStorageJobs", err)
	must("PruneStorageJobs", st.PruneStorageJobs(ctx, 1))
	must("SetRepoFsck", st.SetRepoFsck(ctx, rid, false, "broken"))
	must("SetRepoScrubAt", st.SetRepoScrubAt(ctx, rid))
	unhealthy, err := st.ListUnhealthyRepos(ctx)
	must("ListUnhealthyRepos", err)
	if len(unhealthy) != 1 {
		t.Errorf("ListUnhealthyRepos: %v", unhealthy)
	}
	must("ClearRepoHealthFlag", st.ClearRepoHealthFlag(ctx, rid))
	runID, err := st.StartMirrorRun(ctx, "s3://b", "forged.db")
	must("StartMirrorRun", err)
	must("FinishMirrorRun", st.FinishMirrorRun(ctx, runID, "ok", 100, ""))
	due, err := st.BackupMirrorNeedsAttempt(ctx, "s3://b", "forged.db", time.Now())
	must("BackupMirrorNeedsAttempt", err)
	if due {
		t.Error("a successful backup mirror should not be repeated")
	}
	_, err = st.ListMirrorRuns(ctx, 10)
	must("ListMirrorRuns", err)

	// --- saved replies, runners, protections
	srID, err := st.CreateSavedReply(ctx, uid, "lgtm", "LGTM")
	must("CreateSavedReply", err)
	must("DeleteSavedReply", st.DeleteSavedReply(ctx, uid, srID))
	runner, _, err := st.CreateRunner(ctx, RunnerScope{RepoID: &rid}, "r1", []string{"linux"})
	must("CreateRunner", err)
	must("SetRunnerDisabled", st.SetRunnerDisabled(ctx, runner.ID, "maintenance"))
	must("DeleteRunner", st.DeleteRunner(ctx, runner.ID))
	protID, err := st.CreateProtection(ctx, rid, "main", true, true, true)
	must("CreateProtection", err)
	protID2, err := st.CreateProtection(ctx, rid, "main", false, true, true)
	must("CreateProtection (upsert)", err)
	if protID2 != protID {
		t.Errorf("CreateProtection upsert id = %d, want %d", protID2, protID)
	}
	must("DeleteProtection", st.DeleteProtection(ctx, rid, protID))

	// --- trash + teardown
	must("DeleteRepo", st.DeleteRepo(ctx, forkID))
	_, err = st.PurgeTrash(ctx, future)
	must("PurgeTrash", err)
	if err := st.DeleteOrg(ctx, org.ID); err == nil {
		t.Fatal("an organization that still owns repositories was deleted")
	}
	must("DeleteRepo", st.DeleteRepo(ctx, orgRepo))
	must("DeleteOrg", st.DeleteOrg(ctx, org.ID))
	if err := st.Optimize(ctx); err != nil {
		t.Errorf("Optimize: %v", err)
	}
}

// TestPortability_ConcurrentAllocation guards the read-then-write paths that
// SQLite serialized implicitly (single writer connection) but Postgres runs
// concurrently: per-repo issue numbers and per-job log sequence numbers must
// stay unique under contention on both engines.
func TestPortability_ConcurrentAllocation(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	pipe, err := st.CreatePipeline(ctx, rid, "abc", "refs/heads/main", "ci.yml", "push")
	if err != nil {
		t.Fatal(err)
	}
	jobID, err := st.CreateJob(ctx, pipe.ID, "build", "alpine")
	if err != nil {
		t.Fatal(err)
	}

	const workers, each = 6, 5
	var wg sync.WaitGroup
	var mu sync.Mutex
	numbers := map[int]bool{}
	errs := make(chan error, workers*each*2)
	for w := 0; w < workers; w++ {
		wg.Add(1)
		go func() {
			defer wg.Done()
			for i := 0; i < each; i++ {
				iss, err := st.CreateIssue(ctx, rid, uid, "t", "")
				if err != nil {
					errs <- err
					continue
				}
				mu.Lock()
				if numbers[iss.Number] {
					errs <- fmt.Errorf("duplicate issue number %d", iss.Number)
				}
				numbers[iss.Number] = true
				mu.Unlock()
				if err := st.AppendJobLogAutoSeq(ctx, jobID, "stdout", "line"); err != nil {
					errs <- err
				}
			}
		}()
	}
	wg.Wait()
	close(errs)
	for err := range errs {
		t.Error(err)
	}
	logs, err := st.ListJobLogs(ctx, jobID, 0)
	if err != nil {
		t.Fatal(err)
	}
	if len(logs) != workers*each {
		t.Errorf("job logs = %d, want %d", len(logs), workers*each)
	}
}
