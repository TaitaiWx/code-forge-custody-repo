package store

import (
	"context"
	"testing"
	"time"
)

func TestPasswordResetRoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "oldpass1234", false)

	tok, err := st.CreatePasswordReset(ctx, uid)
	if err != nil {
		t.Fatalf("create reset: %v", err)
	}
	if tok == "" {
		t.Fatal("empty token")
	}

	// Bogus token rejected.
	if _, err := st.ConsumePasswordReset(ctx, "garbage", "newpass1234"); err == nil {
		t.Error("garbage token should be rejected")
	}

	// Real token works.
	gotUID, err := st.ConsumePasswordReset(ctx, tok, "newpass1234")
	if err != nil {
		t.Fatalf("consume: %v", err)
	}
	if gotUID != uid {
		t.Errorf("user id mismatch: %d vs %d", gotUID, uid)
	}

	// Used token can't be reused.
	if _, err := st.ConsumePasswordReset(ctx, tok, "anotherpw1234"); err == nil {
		t.Error("used token should be rejected")
	}

	// New password actually verifies.
	u, _ := st.GetUserByID(ctx, uid)
	if !VerifyPassword("newpass1234", u.PasswordHash) {
		t.Error("new password should verify")
	}
	if VerifyPassword("oldpass1234", u.PasswordHash) {
		t.Error("old password should NOT verify")
	}
}

func TestPasswordResetWipesSessions(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "oldpass1234", false)
	sess, _ := st.CreateSession(ctx, uid, "1.2.3.4", "ua")
	tok, _ := st.CreatePasswordReset(ctx, uid)

	if _, err := st.ConsumePasswordReset(ctx, tok, "newpass1234"); err != nil {
		t.Fatal(err)
	}
	if _, err := st.GetSession(ctx, sess.Token); err == nil {
		t.Error("session should have been wiped after reset")
	}
}

func TestEmailVerification(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)

	at, _ := st.EmailVerifiedAt(ctx, uid)
	if at != nil {
		t.Error("should start unverified")
	}

	tok, err := st.CreateEmailVerification(ctx, uid, "a@x.com")
	if err != nil {
		t.Fatal(err)
	}
	if err := st.ConsumeEmailVerification(ctx, tok); err != nil {
		t.Fatalf("consume: %v", err)
	}
	at, _ = st.EmailVerifiedAt(ctx, uid)
	if at == nil {
		t.Error("should be verified")
	}

	// Replay rejected.
	if err := st.ConsumeEmailVerification(ctx, tok); err == nil {
		t.Error("token should be single-use")
	}
}

func TestTOTPRecoveryCodes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)

	codes, err := st.GenerateTOTPRecoveryCodes(ctx, uid)
	if err != nil {
		t.Fatal(err)
	}
	if len(codes) != 10 {
		t.Errorf("want 10 codes, got %d", len(codes))
	}
	unused, total := st.CountTOTPRecoveryCodes(ctx, uid)
	if unused != 10 || total != 10 {
		t.Errorf("counts: %d/%d", unused, total)
	}
	// Codes are uniquely formatted.
	seen := map[string]bool{}
	for _, c := range codes {
		if len(c) != 14 || c[4] != '-' || c[9] != '-' {
			t.Errorf("malformed code: %q", c)
		}
		if seen[c] {
			t.Errorf("duplicate code: %q", c)
		}
		seen[c] = true
	}
	// Consume one.
	if !st.ConsumeTOTPRecoveryCode(ctx, uid, codes[0]) {
		t.Error("first consume should succeed")
	}
	// Replay fails.
	if st.ConsumeTOTPRecoveryCode(ctx, uid, codes[0]) {
		t.Error("replayed code should fail")
	}
	unused, _ = st.CountTOTPRecoveryCodes(ctx, uid)
	if unused != 9 {
		t.Errorf("after consume: %d unused", unused)
	}
	// Regenerating wipes old codes.
	codes2, _ := st.GenerateTOTPRecoveryCodes(ctx, uid)
	if st.ConsumeTOTPRecoveryCode(ctx, uid, codes[1]) {
		t.Error("old code should not work after regen")
	}
	if !st.ConsumeTOTPRecoveryCode(ctx, uid, codes2[0]) {
		t.Error("new code should work")
	}
}

func TestSessionsListAndRevoke(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	s1, _ := st.CreateSession(ctx, uid, "1.1.1.1", "browser1")
	s2, _ := st.CreateSession(ctx, uid, "2.2.2.2", "browser2")
	s3, _ := st.CreateSession(ctx, uid, "3.3.3.3", "browser3")

	list, _ := st.ListSessionsForUser(ctx, uid)
	if len(list) != 3 {
		t.Errorf("want 3 sessions, got %d", len(list))
	}

	// Revoke all-except-s2 → leaves only s2.
	n, err := st.DeleteUserSessionsExcept(ctx, uid, s2.Token)
	if err != nil {
		t.Fatal(err)
	}
	if n != 2 {
		t.Errorf("revoked %d, want 2", n)
	}
	list, _ = st.ListSessionsForUser(ctx, uid)
	if len(list) != 1 || list[0].Token != s2.Token {
		t.Errorf("expected only s2, got %+v", list)
	}
	// s1 + s3 are gone.
	if _, err := st.GetSession(ctx, s1.Token); err == nil {
		t.Error("s1 should be revoked")
	}
	if _, err := st.GetSession(ctx, s3.Token); err == nil {
		t.Error("s3 should be revoked")
	}
}

func TestWebhookDeliveryRetry(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	wid, _ := st.CreateWebhook(ctx, rid, "http://1.2.3.4/x", "", "push", "raw")

	id, err := st.EnqueueWebhookDelivery(ctx, wid, rid, "push", `{"x":1}`)
	if err != nil {
		t.Fatal(err)
	}

	// Pick up: should appear since next_run_at == now.
	pending, _ := st.ClaimWebhookDeliveries(ctx, time.Now(), 10)
	if len(pending) != 1 || pending[0].ID != id {
		t.Fatalf("pending: %+v", pending)
	}

	// Mark retry with future next_run_at.
	retry := time.Now().Add(time.Hour)
	if err := st.CompleteWebhookDelivery(ctx, pending[0], 0, "boom", retry); err != nil {
		t.Fatal(err)
	}
	// No longer due.
	pending, _ = st.ClaimWebhookDeliveries(ctx, time.Now(), 10)
	if len(pending) != 0 {
		t.Errorf("should not be due, got %+v", pending)
	}
	// Mark exhausted → status=failed.
	pending, err = st.ClaimWebhookDeliveries(ctx, retry, 10)
	if err != nil || len(pending) != 1 || pending[0].ID != id || pending[0].Attempts != 1 {
		t.Fatalf("retry claim: %v %v", pending, err)
	}
	if err := st.CompleteWebhookDelivery(ctx, pending[0], 500, "exhausted", time.Time{}); err != nil {
		t.Fatal(err)
	}
	rows, _ := st.ListDeliveriesForWebhook(ctx, rid, wid, 10)
	if len(rows) != 1 || rows[0].Status != "failed" {
		t.Errorf("expected status=failed, got %+v", rows)
	}
}

func TestPruneOldDeliveries(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	wid, _ := st.CreateWebhook(ctx, rid, "http://x", "", "push", "raw")

	id1, _ := st.EnqueueWebhookDelivery(ctx, wid, rid, "push", "{}")
	id2, _ := st.EnqueueWebhookDelivery(ctx, wid, rid, "push", "{}")
	claimed, err := st.ClaimWebhookDeliveries(ctx, time.Now(), 10)
	if err != nil || len(claimed) != 2 {
		t.Fatalf("claim fixtures: %v %v", claimed, err)
	}
	for _, d := range claimed {
		if err := st.CompleteWebhookDelivery(ctx, d, 200, "", time.Time{}); err != nil {
			t.Fatal(err)
		}
	}

	// Backdate id1's finished_at to long ago.
	_, _ = st.DB().ExecContext(ctx,
		`UPDATE webhook_deliveries SET finished_at = ? WHERE id = ?`,
		"2020-01-01T00:00:00Z", id1)

	n, err := st.PruneOldDeliveries(ctx, 24*time.Hour)
	if err != nil {
		t.Fatal(err)
	}
	if n != 1 {
		t.Errorf("want 1 pruned, got %d", n)
	}
	// Recent one still there.
	rows, _ := st.ListDeliveriesForWebhook(ctx, rid, wid, 10)
	if len(rows) != 1 || rows[0].ID != id2 {
		t.Errorf("expected id2 to survive: %+v", rows)
	}
}
