package store

import (
	"context"
	"testing"
)

// CRUD tests for the next-largest gaps: webhooks, releases, issues, PRs,
// audit. These tables back the user-facing notification / collaboration
// surface; a store-layer bug here corrupts the customer's daily flow long
// before any handler test would see it.

func seedRepo(t *testing.T, st *Store) (int64, int64) {
	t.Helper()
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@a", "alicepass1234", false)
	repoID, err := st.CreateRepo(ctx, uid, "r", "", false)
	if err != nil {
		t.Fatalf("seed repo: %v", err)
	}
	return uid, repoID
}

// ----------------- Webhooks -----------------

func TestCreateAndListWebhooks(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, repoID := seedRepo(t, st)
	ctx := context.Background()

	id, err := st.CreateWebhook(ctx, repoID, "https://h.example.com", "sekret", "push,pr", "")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if id == 0 {
		t.Error("webhook ID zero")
	}

	hooks, err := st.ListWebhooks(ctx, repoID)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(hooks) != 1 || hooks[0].URL != "https://h.example.com" {
		t.Errorf("hooks: %+v", hooks)
	}
}

func TestDeleteWebhook_RemovesFromList(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, repoID := seedRepo(t, st)
	ctx := context.Background()
	id, _ := st.CreateWebhook(ctx, repoID, "https://h", "s", "push", "")
	if err := st.DeleteWebhook(ctx, repoID, id); err != nil {
		t.Fatalf("delete: %v", err)
	}
	hooks, _ := st.ListWebhooks(ctx, repoID)
	if len(hooks) != 0 {
		t.Errorf("after delete: %d hooks remain", len(hooks))
	}
}

// Cross-repo isolation: deleting from repo A must not affect repo B.
func TestDeleteWebhook_RepoIsolation(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "a", "a@a", "alicepass1234", false)
	rA, _ := st.CreateRepo(ctx, uid, "a", "", false)
	rB, _ := st.CreateRepo(ctx, uid, "b", "", false)
	hA, _ := st.CreateWebhook(ctx, rA, "https://a", "s", "push", "")
	st.CreateWebhook(ctx, rB, "https://b", "s", "push", "")

	// Delete on the WRONG repo (hA belongs to rA, not rB) must NOT remove
	// the hook. The handler can either return an error or no-op silently;
	// either is acceptable. The invariant is that rA still has its hook
	// after the call.
	_ = st.DeleteWebhook(ctx, rB, hA)
	hooks, _ := st.ListWebhooks(ctx, rA)
	if len(hooks) != 1 {
		t.Errorf("hook deleted via wrong repo: rA now has %d hooks", len(hooks))
	}
}

// ----------------- Issues -----------------

func TestCreateAndGetIssue(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, repoID := seedRepo(t, st)
	ctx := context.Background()

	iss, err := st.CreateIssue(ctx, repoID, uid, "first issue", "body")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if iss.Number != 1 {
		t.Errorf("first issue should be #1, got #%d", iss.Number)
	}

	got, err := st.GetIssue(ctx, repoID, iss.Number)
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if got.Title != "first issue" {
		t.Errorf("title round-trip failed: %q", got.Title)
	}
}

func TestIssueNumbering_PerRepoSequence(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, repoID := seedRepo(t, st)
	ctx := context.Background()
	for i := 1; i <= 3; i++ {
		iss, err := st.CreateIssue(ctx, repoID, uid, "i", "")
		if err != nil {
			t.Fatalf("create #%d: %v", i, err)
		}
		if int(iss.Number) != i {
			t.Errorf("expected sequential #%d, got #%d", i, iss.Number)
		}
	}
}

func TestListIssues_FiltersByState(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, repoID := seedRepo(t, st)
	ctx := context.Background()
	i1, _ := st.CreateIssue(ctx, repoID, uid, "o1", "")
	st.CreateIssue(ctx, repoID, uid, "o2", "")
	closed, _ := st.CreateIssue(ctx, repoID, uid, "c1", "")
	_ = i1
	_ = uid
	st.UpdateIssueState(ctx, closed.ID, "closed")

	openL, _ := st.ListIssues(ctx, repoID, "open")
	if len(openL) != 2 {
		t.Errorf("open list: want 2, got %d", len(openL))
	}
	closedL, _ := st.ListIssues(ctx, repoID, "closed")
	if len(closedL) != 1 {
		t.Errorf("closed list: want 1, got %d", len(closedL))
	}
}

func TestCountOpenIssues(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, repoID := seedRepo(t, st)
	ctx := context.Background()
	st.CreateIssue(ctx, repoID, uid, "i1", "")
	st.CreateIssue(ctx, repoID, uid, "i2", "")
	c, _ := st.CountOpenIssues(ctx, repoID)
	if c != 2 {
		t.Errorf("count open: want 2, got %d", c)
	}
	// Close one — count must drop.
	iss, _ := st.CreateIssue(ctx, repoID, uid, "i3", "")
	st.UpdateIssueState(ctx, iss.ID, "closed")
	c, _ = st.CountOpenIssues(ctx, repoID)
	if c != 2 {
		t.Errorf("after closing one of three: want 2, got %d", c)
	}
}

func TestAddAndListIssueComments(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, repoID := seedRepo(t, st)
	ctx := context.Background()
	iss, _ := st.CreateIssue(ctx, repoID, uid, "issue", "")

	if _, err := st.AddIssueComment(ctx, iss.ID, uid, "hi"); err != nil {
		t.Fatalf("comment: %v", err)
	}
	st.AddIssueComment(ctx, iss.ID, uid, "second")

	comments, err := st.ListIssueComments(ctx, iss.ID)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(comments) != 2 {
		t.Errorf("want 2 comments, got %d", len(comments))
	}
}

// ----------------- Releases -----------------

func TestCreateAndListReleases(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, repoID := seedRepo(t, st)
	ctx := context.Background()

	r, err := st.CreateRelease(ctx, repoID, uid, "v1.0.0", "First Release", "Notes here", false, false)
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if r.Tag != "v1.0.0" || r.Name != "First Release" {
		t.Errorf("release: %+v", r)
	}

	list, err := st.ListReleases(ctx, repoID)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(list) != 1 || list[0].Tag != "v1.0.0" {
		t.Errorf("list: %+v", list)
	}
}

func TestCreateRelease_DraftFlag(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, repoID := seedRepo(t, st)
	ctx := context.Background()
	r, _ := st.CreateRelease(ctx, repoID, uid, "v0.1.0", "alpha", "", true, false)
	if !r.IsDraft {
		t.Error("IsDraft not persisted")
	}
}

// ----------------- Audit -----------------

func TestRecordAudit_VisibleInList(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, _ := st.CreateUser(context.Background(), "alice", "a@a", "alicepass1234", false)
	ctx := context.Background()

	st.RecordAudit(ctx, AuditEvent{
		Action:     "repo.create",
		ActorID:    uid,
		TargetType: "repo",
		TargetID:   1,
	})
	st.RecordAudit(ctx, AuditEvent{
		Action:     "user.delete",
		ActorID:    uid,
		TargetType: "user",
		TargetID:   2,
	})

	events, err := st.ListAuditEvents(ctx, AuditFilter{Limit: 10})
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(events) < 2 {
		t.Errorf("expected >=2 events, got %d", len(events))
	}
	// Most recent first by default.
	if events[0].Action != "user.delete" {
		t.Errorf("ordering: %+v", events)
	}
}

func TestListAuditEvents_ActionFilter(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, _ := st.CreateUser(context.Background(), "alice", "a@a", "alicepass1234", false)
	ctx := context.Background()

	st.RecordAudit(ctx, AuditEvent{Action: "repo.create", ActorID: uid})
	st.RecordAudit(ctx, AuditEvent{Action: "user.delete", ActorID: uid})
	st.RecordAudit(ctx, AuditEvent{Action: "repo.create", ActorID: uid})

	got, _ := st.ListAuditEvents(ctx, AuditFilter{Action: "repo.create", Limit: 10})
	if len(got) != 2 {
		t.Errorf("filter by action: want 2, got %d", len(got))
	}
	for _, e := range got {
		if e.Action != "repo.create" {
			t.Errorf("leaked action %q", e.Action)
		}
	}
}

// ----------------- User list / count -----------------

func TestListUsers_ReturnsAll(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	st.CreateUser(ctx, "alice", "a@a", "alicepass1234", false)
	st.CreateUser(ctx, "bob", "b@b", "bobpass12345", true)
	users, err := st.ListUsers(ctx)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(users) != 2 {
		t.Errorf("want 2 users, got %d", len(users))
	}
}

func TestCountUsers_MatchesListLength(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	for i, name := range []string{"a", "b", "c"} {
		_ = i
		st.CreateUser(ctx, name, name+"@"+name, "alicepass1234", false)
	}
	c, err := st.CountUsers(ctx)
	if err != nil {
		t.Fatalf("count: %v", err)
	}
	if c != 3 {
		t.Errorf("count: want 3, got %d", c)
	}
}

// ----------------- Site settings -----------------

func TestGetSiteSettings_DefaultsAreSane(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ss, err := st.GetSiteSettings(context.Background())
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	// Default-closed registration (internal-deployment posture).
	if ss.AllowRegistration {
		t.Errorf("AllowRegistration should default to false (internal-safe posture)")
	}
}

func TestSetAllowRegistration_Toggles(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	if err := st.SetAllowRegistration(ctx, true); err != nil {
		t.Fatalf("set true: %v", err)
	}
	ss, _ := st.GetSiteSettings(ctx)
	if !ss.AllowRegistration {
		t.Error("AllowRegistration not persisted")
	}
	st.SetAllowRegistration(ctx, false)
	ss, _ = st.GetSiteSettings(ctx)
	if ss.AllowRegistration {
		t.Error("AllowRegistration didn't flip back")
	}
}
