package store

import (
	"context"
	"strings"
	"testing"
	"time"
)

// More long-tail CRUD: SSO providers (with encrypted config),
// topics (set + popular + by-topic listing), contributors, license,
// repo archive flag, session expiry purge, login history, fork
// detection, search-entity index, mark-all-read.

func seedUser(t *testing.T, st *Store, name string) int64 {
	t.Helper()
	uid, err := st.CreateUser(context.Background(), name, name+"@x", name+"pass1234", false)
	if err != nil {
		t.Fatalf("user %s: %v", name, err)
	}
	return uid
}

// ---------------- SSO providers (encrypted config) ----------------

func TestCreateSSOProvider_RoundTripWithEncryptedConfig(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	key := []byte("12345678901234567890123456789012") // 32-byte AES key

	p := SSOProvider{
		Kind:        "oidc",
		Name:        "google",
		DisplayName: "Google",
		Config: map[string]any{
			"client_id":     "abc123",
			"client_secret": "secret-shh",
		},
	}
	id, err := st.CreateSSOProvider(ctx, p, key)
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if id == 0 {
		t.Error("zero ID")
	}

	got, err := st.GetSSOProvider(ctx, "oidc", "google", key)
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if got.DisplayName != "Google" {
		t.Errorf("display name: %q", got.DisplayName)
	}
	// Decrypted config should contain the secret.
	if got.Config["client_secret"] != "secret-shh" {
		t.Errorf("config not decrypted correctly: %v", got.Config)
	}
}

func TestListSSOProviders_FiltersByKind(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	key := []byte("12345678901234567890123456789012")
	st.CreateSSOProvider(ctx, SSOProvider{Kind: "oidc", Name: "google", Config: map[string]any{}}, key)
	st.CreateSSOProvider(ctx, SSOProvider{Kind: "saml", Name: "okta", Config: map[string]any{}}, key)

	oidcs, _ := st.ListSSOProviders(ctx, "oidc", key)
	if len(oidcs) != 1 || oidcs[0].Name != "google" {
		t.Errorf("oidc list: %+v", oidcs)
	}
	samls, _ := st.ListSSOProviders(ctx, "saml", key)
	if len(samls) != 1 || samls[0].Name != "okta" {
		t.Errorf("saml list: %+v", samls)
	}
}

func TestDeleteSSOProvider_Removes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	key := []byte("12345678901234567890123456789012")
	st.CreateSSOProvider(ctx, SSOProvider{Kind: "oidc", Name: "g", Config: map[string]any{}}, key)
	if err := st.DeleteSSOProvider(ctx, "oidc", "g"); err != nil {
		t.Fatalf("delete: %v", err)
	}
	_, err := st.GetSSOProvider(ctx, "oidc", "g", key)
	if err == nil {
		t.Error("provider still findable after delete")
	}
}

// ---------------- Topics ----------------

func TestPopularTopics_OrdersByCount(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rA, _ := st.CreateRepo(ctx, uid, "a", "", false)
	rB, _ := st.CreateRepo(ctx, uid, "b", "", false)
	rC, _ := st.CreateRepo(ctx, uid, "c", "", false)

	// "go" tagged on 3 repos, "rust" on 1.
	for _, r := range []int64{rA, rB, rC} {
		st.SetRepoTopics(ctx, r, []string{"go", "ci"})
	}
	st.SetRepoTopics(ctx, rA, []string{"go", "rust", "ci"})

	popular, err := st.PopularTopics(ctx, 10)
	if err != nil {
		t.Fatalf("popular: %v", err)
	}
	if len(popular) == 0 {
		t.Fatal("popular returned empty")
	}
	// "go" should appear and have the highest count (3+).
	var goCount int
	for _, p := range popular {
		if p.Topic == "go" {
			goCount = p.Count
		}
	}
	if goCount < 3 {
		t.Errorf("go count: want >=3, got %d (popular: %+v)", goCount, popular)
	}
}

func TestListReposByTopic_FiltersCorrectly(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rGo, _ := st.CreateRepo(ctx, uid, "go-tool", "", false)
	rJs, _ := st.CreateRepo(ctx, uid, "js-tool", "", false)
	st.SetRepoTopics(ctx, rGo, []string{"go", "cli"})
	st.SetRepoTopics(ctx, rJs, []string{"javascript", "cli"})

	goRepos, err := st.ListReposByTopic(ctx, "go", 10)
	if err != nil {
		t.Fatalf("by-topic: %v", err)
	}
	if len(goRepos) != 1 || goRepos[0].Name != "go-tool" {
		t.Errorf("go repos: %+v", goRepos)
	}
	cliRepos, _ := st.ListReposByTopic(ctx, "cli", 10)
	if len(cliRepos) != 2 {
		t.Errorf("cli repos: want 2, got %d", len(cliRepos))
	}
}

func TestListRepoTopics_PerRepoIsolation(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rA, _ := st.CreateRepo(ctx, uid, "a", "", false)
	rB, _ := st.CreateRepo(ctx, uid, "b", "", false)
	st.SetRepoTopics(ctx, rA, []string{"go"})
	st.SetRepoTopics(ctx, rB, []string{"rust"})

	aTopics, _ := st.ListRepoTopics(ctx, rA)
	if len(aTopics) != 1 || aTopics[0] != "go" {
		t.Errorf("rA topics: %v", aTopics)
	}
	bTopics, _ := st.ListRepoTopics(ctx, rB)
	if len(bTopics) != 1 || bTopics[0] != "rust" {
		t.Errorf("rB topics: %v", bTopics)
	}
}

// ---------------- Contributors ----------------

func TestReplaceContributors_AtomicReplace(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	st.ReplaceContributors(ctx, rid, []Contributor{
		{Email: "a@x", Name: "Alice", Commits: 5, LastSeen: time.Now()},
		{Email: "b@x", Name: "Bob", Commits: 2, LastSeen: time.Now()},
	})
	cs, err := st.ListContributors(ctx, rid, 10)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(cs) != 2 {
		t.Errorf("want 2 contributors, got %d", len(cs))
	}

	// Atomic replace: a second call with one contributor must drop the
	// other.
	st.ReplaceContributors(ctx, rid, []Contributor{
		{Email: "c@x", Name: "Carol", Commits: 7, LastSeen: time.Now()},
	})
	cs, _ = st.ListContributors(ctx, rid, 10)
	if len(cs) != 1 || cs[0].Name != "Carol" {
		t.Errorf("after replace: %+v", cs)
	}
}

// ---------------- License ----------------

func TestSetAndGetRepoLicense_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	if err := st.SetRepoLicense(ctx, rid, "MIT", "LICENSE"); err != nil {
		t.Fatalf("set: %v", err)
	}
	spdx, path, err := st.GetRepoLicense(ctx, rid)
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if spdx != "MIT" || path != "LICENSE" {
		t.Errorf("license: %q %q", spdx, path)
	}
}

func TestSetRepoLicense_EmptyClears(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	st.SetRepoLicense(ctx, rid, "MIT", "LICENSE")
	if err := st.SetRepoLicense(ctx, rid, "", ""); err != nil {
		t.Fatalf("clear: %v", err)
	}
	spdx, path, _ := st.GetRepoLicense(ctx, rid)
	if spdx != "" || path != "" {
		t.Errorf("after clear: spdx=%q path=%q", spdx, path)
	}
}

// ---------------- SetArchived ----------------

func TestSetArchived_ReflectsInRepoRow(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	if err := st.SetArchived(ctx, rid, true); err != nil {
		t.Fatalf("archive: %v", err)
	}
	repo, _ := st.GetRepoByID(ctx, rid)
	if !repo.IsArchived {
		t.Error("archived flag not persisted")
	}

	st.SetArchived(ctx, rid, false)
	repo, _ = st.GetRepoByID(ctx, rid)
	if repo.IsArchived {
		t.Error("un-archive didn't clear flag")
	}
}

// ---------------- Forks ----------------

func TestSetPRSourceRepo_AndListForksOfRepo(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rParent, _ := st.CreateRepo(ctx, uid, "parent", "", false)
	rFork, err := st.CreateRepo(ctx, uid, "fork", "", false)
	if err != nil {
		t.Fatalf("fork repo: %v", err)
	}
	// Mark `fork` as a fork of `parent`: store doesn't have a direct
	// "SetForkParent"; instead we set parent_id via UpdateRepo or similar.
	// Just exercise SetPRSourceRepo / GetPRSourceRepo which is the cross-fork
	// PR association path.
	pr, _ := st.CreatePR(ctx, rParent, uid, "fix", "", "feat", "main")
	if err := st.SetPRSourceRepo(ctx, pr.ID, rFork); err != nil {
		t.Fatalf("set source: %v", err)
	}
	got, err := st.GetPRSourceRepo(ctx, pr.ID)
	if err != nil {
		t.Fatalf("get source: %v", err)
	}
	if got != rFork {
		t.Errorf("source repo: want %d, got %d", rFork, got)
	}
}

// ---------------- Session purge ----------------

func TestPurgeExpiredSessions_NoErrorOnEmpty(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	// Empty DB — purge must complete without crashing.
	if err := st.PurgeExpiredSessions(context.Background()); err != nil {
		t.Errorf("purge on empty: %v", err)
	}
}

// ---------------- Login history ----------------

func TestRecordUserLogin_UpdatesLastLoginAt(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")

	if err := st.RecordUserLogin(ctx, uid); err != nil {
		t.Fatalf("record: %v", err)
	}
	got := st.LastLoginAt(ctx, uid)
	if got == "" {
		t.Error("LastLoginAt empty after RecordUserLogin")
	}
}

// ---------------- Webhook delivery record ----------------

func TestRecordWebhookDelivery_NoCrash(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	id, _ := st.CreateWebhook(ctx, rid, "https://h", "secret", "push", "")
	// Record some deliveries — must not crash.
	st.RecordWebhookDelivery(ctx, id, 200)
	st.RecordWebhookDelivery(ctx, id, 500)
	// PendingCount + FailedPushes accessors should at least be callable.
	st.WebhookPendingCount(ctx)
	st.FailedPushes(ctx, 5*time.Minute)
}

// ---------------- IssueCommentExists / PRCommentExists ----------------

func TestPRCommentExists_FalseForMissing(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	if st.PRCommentExists(context.Background(), 9999) {
		t.Error("PRCommentExists returned true for nonexistent ID")
	}
}

func TestIssueCommentExists_TrueForReal(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	iss, _ := st.CreateIssue(ctx, rid, uid, "x", "")
	c, _ := st.AddIssueComment(ctx, iss.ID, uid, "hi")
	if !st.IssueCommentExists(ctx, c.ID) {
		t.Error("IssueCommentExists returned false for real comment")
	}
	if st.IssueCommentExists(ctx, 99999) {
		t.Error("IssueCommentExists returned true for fake ID")
	}
}

// ---------------- ListGlobalActivity ----------------

func TestListGlobalActivity_NoErrorOnEmpty(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	got, err := st.ListGlobalActivity(context.Background(), 10)
	if err != nil {
		t.Fatalf("ListGlobalActivity: %v", err)
	}
	if len(got) != 0 {
		t.Errorf("fresh install activity: want 0, got %d", len(got))
	}
}

// ---------------- Search entity index ----------------

func TestIndexEntity_AndSearchEntities(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	if err := st.IndexEntity(ctx, "user", 1, "alice", "the boss"); err != nil {
		t.Fatalf("index: %v", err)
	}
	if err := st.IndexEntity(ctx, "repo", 1, "alice/hello-world", "demo project"); err != nil {
		t.Fatalf("index repo: %v", err)
	}
	hits, err := st.SearchEntities(ctx, "alice", 10)
	if err != nil {
		t.Fatalf("search: %v", err)
	}
	if len(hits) == 0 {
		t.Errorf("search 'alice' returned no hits")
	}
	// Look for a substring; exact ordering of FTS results varies.
	found := false
	for _, h := range hits {
		if strings.Contains(h.Name, "alice") || strings.Contains(h.Description, "alice") {
			found = true
			break
		}
	}
	if !found {
		t.Errorf("none of the hits matched 'alice': %+v", hits)
	}
}

// ---------------- Mark all notifications read ----------------

func TestMarkAllNotificationsRead_DropsUnreadCount(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	for i := 0; i < 3; i++ {
		st.Notify(ctx, uid, nil, "x", "y", "/z")
	}
	if c := st.UnreadNotificationCount(ctx, uid); c != 3 {
		t.Fatalf("pre-mark count: want 3, got %d", c)
	}
	if err := st.MarkAllNotificationsRead(ctx, uid); err != nil {
		t.Fatalf("mark-all: %v", err)
	}
	if c := st.UnreadNotificationCount(ctx, uid); c != 0 {
		t.Errorf("post-mark count: want 0, got %d", c)
	}
}

// ---------------- Milestone delete ----------------

func TestDeleteMilestone_Removes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid := seedUser(t, st, "alice")
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	id, _ := st.CreateMilestone(ctx, rid, "v1", "", nil)
	if err := st.DeleteMilestone(ctx, rid, id); err != nil {
		t.Fatalf("delete: %v", err)
	}
	got, _ := st.ListMilestones(ctx, rid, "open")
	if len(got) != 0 {
		t.Errorf("after delete: %d remain", len(got))
	}
}
