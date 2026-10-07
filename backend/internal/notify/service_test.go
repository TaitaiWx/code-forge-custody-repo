package notify

import (
	"context"
	"errors"
	"path/filepath"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/email"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

// Service-level UT for the notify package. The existing test only covered
// ExtractMentions; this adds coverage for every other public method
// (truncate, MailerEnabled, SendTestEmail's nil-mailer branch,
// SendPasswordReset / SendEmailVerification's safe-bail paths, Notify and
// NotifyMentions). The contract that matters: missing SMTP / nil user /
// empty email never crashes — these methods are called from request
// handlers and a panic here would surface as a customer-blocking 500.

// realStore returns a fresh in-memory-backed Store (per-test temp file)
// so notify code paths that hit the store layer work as production would.
func realStore(t *testing.T) *store.Store {
	t.Helper()
	dbPath := filepath.Join(t.TempDir(), "notify_test.db")
	storetest.WriteMigrated(t, dbPath)
	st, err := store.Open(dbPath)
	if err != nil {
		t.Fatalf("open: %v", err)
	}
	if err := st.Migrate(context.Background()); err != nil {
		t.Fatalf("migrate: %v", err)
	}
	t.Cleanup(func() { st.Close() })
	return st
}

// --- truncate (pure function) ------------------------------------------

func TestTruncate_ShortStringUnchanged(t *testing.T) {
	if got := truncate("hi", 80); got != "hi" {
		t.Errorf("truncate('hi', 80) = %q, want 'hi'", got)
	}
}

func TestTruncate_LongStringElided(t *testing.T) {
	long := strings.Repeat("a", 100)
	got := truncate(long, 10)
	if !strings.HasSuffix(got, "…") {
		t.Errorf("truncate didn't add ellipsis: %q", got)
	}
	// Length: 10 chars (the cap) + 1 ellipsis rune. As a byte length,
	// the ellipsis takes 3 bytes (UTF-8). We assert on rune count so
	// the test reads more naturally.
	if runeCount(got) != 11 {
		t.Errorf("truncated rune count: %d, want 11", runeCount(got))
	}
}

func TestTruncate_ExactLengthUnchanged(t *testing.T) {
	s := strings.Repeat("x", 10)
	if got := truncate(s, 10); got != s {
		t.Errorf("at-cap string was elided: %q", got)
	}
}

func TestTruncate_Empty(t *testing.T) {
	if got := truncate("", 80); got != "" {
		t.Errorf("truncate('', 80) = %q, want ''", got)
	}
}

func runeCount(s string) int {
	c := 0
	for range s {
		c++
	}
	return c
}

// --- New / MailerEnabled / siteURL normalization -----------------------

func TestNew_DefaultsSiteURLWhenEmpty(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "")
	if !strings.HasPrefix(svc.siteURL, "http://") {
		t.Errorf("empty siteURL didn't default: %q", svc.siteURL)
	}
}

func TestNew_TrimsTrailingSlash(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "https://forge.example.com/")
	if strings.HasSuffix(svc.siteURL, "/") {
		t.Errorf("trailing slash retained: %q", svc.siteURL)
	}
	// Double slash should also be cleaned (TrimRight).
	svc2 := New(st, nil, "https://x/////")
	if strings.HasSuffix(svc2.siteURL, "/") {
		t.Errorf("multi-slash not trimmed: %q", svc2.siteURL)
	}
}

func TestMailerEnabled_NilMailerIsFalse(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "")
	if svc.MailerEnabled() {
		t.Error("nil mailer reported as enabled")
	}
}

// A mailer with empty Host or From is NOT enabled — that's the production
// check that prevents accidental email send when admin half-configured SMTP.
func TestMailerEnabled_EmptyConfigIsDisabled(t *testing.T) {
	st := realStore(t)
	m := email.New(email.Config{}) // no host, no from
	svc := New(st, m, "")
	if svc.MailerEnabled() {
		t.Error("empty SMTP config reported as enabled — would silently fail to send")
	}
}

func TestMailerEnabled_ConfiguredIsEnabled(t *testing.T) {
	st := realStore(t)
	m := email.New(email.Config{
		Host: "smtp.example.com", Port: 587, From: "noreply@example.com",
	})
	svc := New(st, m, "")
	if !svc.MailerEnabled() {
		t.Error("fully-configured SMTP not reported as enabled")
	}
}

// --- SendTestEmail safe-bail ------------------------------------------

func TestSendTestEmail_NoMailerReturnsError(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "")
	err := svc.SendTestEmail("u@x.com", "subj", "body")
	if err == nil {
		t.Error("SendTestEmail with no mailer should return error, not pretend success")
	}
	// Error should mention SMTP / configuration so the admin UI surfaces
	// a helpful message — not an opaque "send failed."
	if !strings.Contains(err.Error(), "smtp") && !strings.Contains(err.Error(), "configured") {
		t.Errorf("error message not actionable: %v", err)
	}
}

// --- SendPasswordReset safe-bail paths --------------------------------

func TestSendPasswordReset_NilUserNoError(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "")
	if err := svc.SendPasswordReset(context.Background(), nil, "https://x"); err != nil {
		t.Errorf("nil user should bail safely, got error: %v", err)
	}
}

func TestSendPasswordReset_EmptyEmailNoError(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "")
	u := &store.User{ID: 1, Username: "alice", Email: ""}
	if err := svc.SendPasswordReset(context.Background(), u, "https://x"); err != nil {
		t.Errorf("user with no email should bail safely, got: %v", err)
	}
}

func TestSendPasswordReset_NoMailerNoError(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "")
	u := &store.User{ID: 1, Username: "alice", Email: "alice@x.com"}
	if err := svc.SendPasswordReset(context.Background(), u, "https://x"); err != nil {
		t.Errorf("nil mailer should bail safely, got: %v", err)
	}
}

// --- SendEmailVerification safe-bail paths ----------------------------

func TestSendEmailVerification_NilUserNoError(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "")
	if err := svc.SendEmailVerification(context.Background(), nil, "https://x"); err != nil {
		t.Errorf("nil user verification: %v", err)
	}
}

func TestSendEmailVerification_EmptyEmailNoError(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "")
	u := &store.User{Username: "alice"}
	if err := svc.SendEmailVerification(context.Background(), u, "https://x"); err != nil {
		t.Errorf("empty-email verification: %v", err)
	}
}

// --- Notify creates an in-app notification record ----------------------

func TestNotify_CreatesStoreRecord(t *testing.T) {
	st := realStore(t)
	ctx := context.Background()
	uid, err := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	if err != nil {
		t.Fatalf("create user: %v", err)
	}
	// Pass nil repoID — the simplest path through Notify that doesn't
	// require seeding a real repo for the FK. Some notifications (admin
	// system events, follow-ups) really are not tied to a repo.
	svc := New(st, nil, "")
	svc.Notify(ctx, uid, nil, "issue.opened", "Test summary", "/x/y/issues/1")

	// The call should have produced an unread-count of at least 1.
	count := st.UnreadNotificationCount(ctx, uid)
	if count < 1 {
		t.Errorf("after Notify: unread count = %d, want >= 1", count)
	}
}

// --- NotifyMentions: actor self-skip + unknown-user skip --------------

func TestNotifyMentions_SkipsActor(t *testing.T) {
	st := realStore(t)
	ctx := context.Background()
	aliceID, _ := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	st.CreateUser(ctx, "bob", "b@x.com", "bobpass12345", false)

	svc := New(st, nil, "")
	// Body mentions @alice AND @bob, but actor is alice — alice should NOT
	// be notified about her own mention.
	svc.NotifyMentions(ctx, "hi @alice and @bob look at this", nil,
		"issue.comment", "Test", "/x/y/issues/1", aliceID)

	aliceCount := st.UnreadNotificationCount(ctx, aliceID)
	if aliceCount != 0 {
		t.Errorf("actor (alice) was notified about her own mention: count=%d", aliceCount)
	}
}

func TestNotifyMentions_NotifiesEachMentioned(t *testing.T) {
	st := realStore(t)
	ctx := context.Background()
	aliceID, _ := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	bobID, _ := st.CreateUser(ctx, "bob", "b@x.com", "bobpass12345", false)
	carolID, _ := st.CreateUser(ctx, "carol", "c@x.com", "carolpass1234", false)

	svc := New(st, nil, "")
	svc.NotifyMentions(ctx, "ping @bob and @carol", nil,
		"issue.comment", "T", "/x/y/issues/1", aliceID)

	bobCount := st.UnreadNotificationCount(ctx, bobID)
	carolCount := st.UnreadNotificationCount(ctx, carolID)
	if bobCount != 1 {
		t.Errorf("bob unread: want 1, got %d", bobCount)
	}
	if carolCount != 1 {
		t.Errorf("carol unread: want 1, got %d", carolCount)
	}
}

func TestNotifyMentions_UnknownUserIsSkipped(t *testing.T) {
	st := realStore(t)
	ctx := context.Background()
	aliceID, _ := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	svc := New(st, nil, "")
	// "@ghost" doesn't exist — must not crash, must not create stray records.
	svc.NotifyMentions(ctx, "cc @ghost", nil, "issue.comment", "T", "/x", aliceID)

	// Alice (actor) shouldn't be notified.
	aliceCount := st.UnreadNotificationCount(ctx, aliceID)
	if aliceCount != 0 {
		t.Errorf("alice unread: want 0, got %d (mention should be skipped)", aliceCount)
	}
}

// Sanity: if mentions appear but there are no users, NotifyMentions
// completes without error.
func TestNotifyMentions_NoUsersNoError(t *testing.T) {
	st := realStore(t)
	svc := New(st, nil, "")
	// Should not panic.
	svc.NotifyMentions(context.Background(), "hi @nobody", nil, "x", "y", "/z", 0)
	// Sanity: we got here without panic.
	_ = errors.New
}
