package store

import (
	"context"
	"testing"
	"time"
)

// Social (stars, watches) + sessions + labels + milestones + GPG CRUD.
// These tables back daily-touchpoint features — every user clicks a star,
// every login creates a session, every PR review references labels.
// Coverage gap here = silent corruption customer-side.

// ---------------- Stars ----------------

func TestStar_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	if st.IsStarred(ctx, uid, rid) {
		t.Error("freshly-created repo should not be starred")
	}
	if err := st.Star(ctx, uid, rid); err != nil {
		t.Fatalf("Star: %v", err)
	}
	if !st.IsStarred(ctx, uid, rid) {
		t.Error("after Star: IsStarred=false")
	}
	if c := st.StarCount(ctx, rid); c != 1 {
		t.Errorf("StarCount: want 1, got %d", c)
	}
	if err := st.Unstar(ctx, uid, rid); err != nil {
		t.Fatalf("Unstar: %v", err)
	}
	if st.IsStarred(ctx, uid, rid) {
		t.Error("after Unstar: still starred")
	}
}

// Idempotent: starring twice doesn't error and doesn't double-count.
func TestStar_IdempotentInsert(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	if err := st.Star(ctx, uid, rid); err != nil {
		t.Fatalf("first star: %v", err)
	}
	if err := st.Star(ctx, uid, rid); err != nil {
		t.Errorf("second star errored (must be idempotent): %v", err)
	}
	if c := st.StarCount(ctx, rid); c != 1 {
		t.Errorf("StarCount after double-star: want 1, got %d", c)
	}
}

// Star isolation: alice's star ≠ bob's view.
func TestStar_PerUserIsolation(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	aid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	bid, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	rid, _ := st.CreateRepo(ctx, aid, "r", "", false)
	st.Star(ctx, aid, rid)
	if !st.IsStarred(ctx, aid, rid) {
		t.Error("alice should see her star")
	}
	if st.IsStarred(ctx, bid, rid) {
		t.Error("bob shouldn't see alice's star as his own")
	}
	if c := st.StarCount(ctx, rid); c != 1 {
		t.Errorf("StarCount: want 1, got %d", c)
	}
}

// ---------------- Watches ----------------

func TestWatch_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	if st.IsWatching(ctx, uid, rid) {
		t.Error("fresh: shouldn't be watching")
	}
	if err := st.Watch(ctx, uid, rid); err != nil {
		t.Fatalf("Watch: %v", err)
	}
	if !st.IsWatching(ctx, uid, rid) {
		t.Error("after Watch: not watching")
	}
	st.Unwatch(ctx, uid, rid)
	if st.IsWatching(ctx, uid, rid) {
		t.Error("after Unwatch: still watching")
	}
}

func TestWatch_AnonUserNotWatching(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	// userID=0 means anon. IsWatching must short-circuit to false
	// without a DB query that might match user_id=0 by accident.
	if st.IsWatching(context.Background(), 0, 1) {
		t.Error("anon should not be reported as watching")
	}
}

// ---------------- Sessions ----------------

func TestCreateSession_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	sess, err := st.CreateSession(ctx, uid, "127.0.0.1", "test-ua")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if sess.Token == "" {
		t.Error("token empty")
	}
	got, err := st.GetSession(ctx, sess.Token)
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if got.UserID != uid {
		t.Errorf("session UserID: want %d, got %d", uid, got.UserID)
	}
}

func TestGetSession_UnknownTokenErrors(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, err := st.GetSession(context.Background(), "totally-fake-token")
	if err == nil {
		t.Error("GetSession of unknown token returned no error")
	}
}

func TestDeleteSession_Removes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	sess, _ := st.CreateSession(ctx, uid, "127.0.0.1", "ua")
	if err := st.DeleteSession(ctx, sess.Token); err != nil {
		t.Fatalf("delete: %v", err)
	}
	if _, err := st.GetSession(ctx, sess.Token); err == nil {
		t.Error("session still retrievable after delete")
	}
}

func TestTouchSession_DoesNotError(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	sess, _ := st.CreateSession(ctx, uid, "127.0.0.1", "ua")
	// Touch is fire-and-forget (returns nothing). Just must not panic on
	// a real or fake token.
	st.TouchSession(ctx, sess.Token)
	st.TouchSession(ctx, "nonexistent-token")
}

func TestRevokeOtherSessions_KeepsOne(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	keep, _ := st.CreateSession(ctx, uid, "ip-1", "browser-a")
	other1, _ := st.CreateSession(ctx, uid, "ip-2", "browser-b")
	other2, _ := st.CreateSession(ctx, uid, "ip-3", "browser-c")

	n, err := st.RevokeOtherSessions(ctx, uid, keep.Token)
	if err != nil {
		t.Fatalf("revoke: %v", err)
	}
	if n != 2 {
		t.Errorf("revoked count: want 2, got %d", n)
	}
	// kept session still works.
	if _, err := st.GetSession(ctx, keep.Token); err != nil {
		t.Errorf("kept session lost: %v", err)
	}
	// other sessions gone.
	for _, tok := range []string{other1.Token, other2.Token} {
		if _, err := st.GetSession(ctx, tok); err == nil {
			t.Errorf("other session %q still alive", tok)
		}
	}
}

// ---------------- Labels ----------------

func TestCreateAndListLabels(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	id, err := st.CreateLabel(ctx, rid, "bug", "#ff0000", "Something's broken")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if id == 0 {
		t.Error("zero label ID")
	}

	labels, err := st.ListLabels(ctx, rid)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(labels) != 1 || labels[0].Name != "bug" {
		t.Errorf("labels: %+v", labels)
	}
}

func TestUpdateLabel_PersistsAcrossList(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	id, _ := st.CreateLabel(ctx, rid, "bug", "#ff0000", "old desc")

	if err := st.UpdateLabel(ctx, rid, id, "wontfix", "#888888", "new desc"); err != nil {
		t.Fatalf("update: %v", err)
	}
	labels, _ := st.ListLabels(ctx, rid)
	if len(labels) != 1 || labels[0].Name != "wontfix" || labels[0].Color != "#888888" {
		t.Errorf("update didn't persist: %+v", labels)
	}
}

func TestDeleteLabel_Removes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	id, _ := st.CreateLabel(ctx, rid, "bug", "#f00", "")
	st.CreateLabel(ctx, rid, "keep", "#0f0", "")

	if err := st.DeleteLabel(ctx, rid, id); err != nil {
		t.Fatalf("delete: %v", err)
	}
	labels, _ := st.ListLabels(ctx, rid)
	if len(labels) != 1 || labels[0].Name != "keep" {
		t.Errorf("after delete: %+v", labels)
	}
}

// Cross-repo isolation: deleting from wrong repo must not affect.
func TestDeleteLabel_RepoIsolation(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rA, _ := st.CreateRepo(ctx, uid, "a", "", false)
	rB, _ := st.CreateRepo(ctx, uid, "b", "", false)
	labelA, _ := st.CreateLabel(ctx, rA, "bug", "#f00", "")

	// Delete label A via repo B's scope — must NOT affect A.
	_ = st.DeleteLabel(ctx, rB, labelA)
	labels, _ := st.ListLabels(ctx, rA)
	if len(labels) != 1 {
		t.Errorf("label deleted via wrong repo: rA now has %d", len(labels))
	}
}

// ---------------- Milestones ----------------

func TestCreateAndListMilestones(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)

	due := time.Date(2026, 6, 1, 0, 0, 0, 0, time.UTC)
	id, err := st.CreateMilestone(ctx, rid, "v1.0", "First release", &due)
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if id == 0 {
		t.Error("zero milestone ID")
	}
	got, err := st.ListMilestones(ctx, rid, "open")
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(got) != 1 || got[0].Title != "v1.0" {
		t.Errorf("milestones: %+v", got)
	}
}

func TestUpdateMilestoneState_FlipsState(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	id, _ := st.CreateMilestone(ctx, rid, "v1", "", nil)

	if err := st.UpdateMilestoneState(ctx, rid, id, "closed"); err != nil {
		t.Fatalf("close: %v", err)
	}
	open, _ := st.ListMilestones(ctx, rid, "open")
	if len(open) != 0 {
		t.Errorf("after close, open list has %d", len(open))
	}
	closed, _ := st.ListMilestones(ctx, rid, "closed")
	if len(closed) != 1 {
		t.Errorf("after close, closed list has %d", len(closed))
	}
}

// ---------------- GPG keys ----------------

func TestListGPGKeys_FreshUserEmpty(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	keys, err := st.ListGPGKeys(ctx, uid)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(keys) != 0 {
		t.Errorf("fresh user GPG keys: want 0, got %d", len(keys))
	}
}

// ---------------- Notification mark-read ----------------

func TestMarkNotificationRead_OnlyOwnerCanMark(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	aliceID, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	bobID, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)

	// Generate notification for alice.
	st.Notify(ctx, aliceID, nil, "test", "summary", "/x")
	notifs, _ := st.ListNotifications(ctx, aliceID, true, 10)
	if len(notifs) == 0 {
		t.Fatal("alice should have 1 notification")
	}
	notifID := notifs[0].ID

	// Bob tries to mark alice's notification read — should NOT succeed
	// (cross-user notification access = security leak).
	_ = st.MarkNotificationRead(ctx, bobID, notifID)
	// Re-check unread count for alice — still 1.
	if c := st.UnreadNotificationCount(ctx, aliceID); c != 1 {
		t.Errorf("bob marked alice's notif: alice unread = %d, want 1", c)
	}

	// Alice marks her own — count drops.
	if err := st.MarkNotificationRead(ctx, aliceID, notifID); err != nil {
		t.Fatalf("alice mark: %v", err)
	}
	if c := st.UnreadNotificationCount(ctx, aliceID); c != 0 {
		t.Errorf("after alice marked: unread = %d, want 0", c)
	}
}
