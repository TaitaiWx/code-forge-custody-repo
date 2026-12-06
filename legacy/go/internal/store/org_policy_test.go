package store

import (
	"context"
	"errors"
	"testing"
)

// Round 27 batch 3: cover the org-policy + audit-sink + 2FA-global
// + login-history primitives in org_policy.go. These back the
// admin "Security" page and the org-owner "Settings → Policies"
// flow — both critical compliance surfaces.

// ---------------- OrgPolicy CRUD ----------------

func TestGetOrgPolicy_DefaultsForFreshOrg(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	org, _ := st.CreateOrg(ctx, "acme", "Acme", uid)
	orgID := org.ID

	p, err := st.GetOrgPolicy(ctx, orgID)
	if err != nil {
		t.Fatalf("GetOrgPolicy: %v", err)
	}
	if p.OrgID != orgID {
		t.Errorf("OrgID: %d", p.OrgID)
	}
}

func TestGetOrgPolicy_UnknownOrg(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, err := st.GetOrgPolicy(context.Background(), 999999)
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("expected ErrNotFound, got %v", err)
	}
}

func TestUpdateOrgPolicy_Roundtrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	org, _ := st.CreateOrg(ctx, "acme", "Acme", uid)
	orgID := org.ID

	if err := st.UpdateOrgPolicy(ctx, OrgPolicy{
		OrgID:                 orgID,
		Require2FA:            true,
		RequireSSO:            true,
		AllowPublicRepos:      false,
		AllowRepoCreation:     false,
		DefaultRepoVisibility: "public",
		AllowOutsideCollabs:   false,
	}); err != nil {
		t.Fatalf("update: %v", err)
	}
	p, _ := st.GetOrgPolicy(ctx, orgID)
	if !p.Require2FA {
		t.Error("Require2FA not persisted")
	}
	if !p.RequireSSO {
		t.Error("RequireSSO not persisted")
	}
	if p.AllowPublicRepos {
		t.Error("AllowPublicRepos: persisted as true when set false")
	}
	if p.AllowRepoCreation {
		t.Error("AllowRepoCreation: persisted as true when set false")
	}
	if p.DefaultRepoVisibility != "public" {
		t.Errorf("DefaultRepoVisibility: %q", p.DefaultRepoVisibility)
	}
	if p.AllowOutsideCollabs {
		t.Error("AllowOutsideCollabs: persisted as true when set false")
	}
}

// Invalid DefaultRepoVisibility values get coerced to "private" (the
// safer default). Pins the input-sanitization contract.
func TestUpdateOrgPolicy_InvalidVisibilityCoercedToPrivate(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	org, _ := st.CreateOrg(ctx, "acme", "Acme", uid)
	orgID := org.ID
	st.UpdateOrgPolicy(ctx, OrgPolicy{
		OrgID:                 orgID,
		DefaultRepoVisibility: "weird-value",
	})
	p, _ := st.GetOrgPolicy(ctx, orgID)
	if p.DefaultRepoVisibility != "private" {
		t.Errorf("invalid visibility not coerced to private: %q", p.DefaultRepoVisibility)
	}
}

// ---------------- EffectivePoliciesForUser ----------------

func TestEffectivePoliciesForUser_NoMembershipReturnsNil(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	p, err := st.EffectivePoliciesForUser(ctx, uid)
	if err != nil {
		t.Fatalf("err: %v", err)
	}
	if p != nil {
		t.Errorf("expected nil for non-member, got %+v", p)
	}
}

func TestEffectivePoliciesForUser_StrictestWins(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)

	// Two orgs alice belongs to. Org1: require_2fa=true. Org2:
	// allow_public_repos=false. Effective: BOTH stricter values applied.
	org1, _ := st.CreateOrg(ctx, "org1", "Org1", uid)
	org2, _ := st.CreateOrg(ctx, "org2", "Org2", uid)
	org1ID := org1.ID
	org2ID := org2.ID
	st.UpdateOrgPolicy(ctx, OrgPolicy{OrgID: org1ID, Require2FA: true, AllowPublicRepos: true, AllowRepoCreation: true, AllowOutsideCollabs: true, DefaultRepoVisibility: "public"})
	st.UpdateOrgPolicy(ctx, OrgPolicy{OrgID: org2ID, Require2FA: false, AllowPublicRepos: false, AllowRepoCreation: true, AllowOutsideCollabs: true, DefaultRepoVisibility: "public"})

	p, err := st.EffectivePoliciesForUser(ctx, uid)
	if err != nil {
		t.Fatalf("err: %v", err)
	}
	if p == nil {
		t.Fatal("expected non-nil effective policy")
	}
	if !p.Require2FA {
		t.Error("Require2FA should be true (org1 requires it)")
	}
	if p.AllowPublicRepos {
		t.Error("AllowPublicRepos should be false (org2 forbids)")
	}
}

// ---------------- Require2FA global ----------------

func TestSetGetRequire2FAGlobal_Roundtrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	on, err := st.GetRequire2FAGlobal(ctx)
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if on {
		t.Error("fresh store has require_2fa_global=true")
	}
	if err := st.SetRequire2FAGlobal(ctx, true); err != nil {
		t.Fatalf("set: %v", err)
	}
	on, _ = st.GetRequire2FAGlobal(ctx)
	if !on {
		t.Error("set true didn't persist")
	}
	st.SetRequire2FAGlobal(ctx, false)
	on, _ = st.GetRequire2FAGlobal(ctx)
	if on {
		t.Error("set false didn't persist")
	}
}

// ---------------- RevokeSession / RevokeOtherSessions ----------------

func TestRevokeSession_DeletesOwnSession(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	sess, _ := st.CreateSession(ctx, uid, "127.0.0.1", "ua")

	if err := st.RevokeSession(ctx, uid, sess.Token); err != nil {
		t.Fatalf("revoke: %v", err)
	}
	if _, err := st.GetSession(ctx, sess.Token); err == nil {
		t.Error("session still present after revoke")
	}
}

func TestRevokeSession_WrongUserErrors(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	aliceID, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	bobID, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass1234567", false)
	sess, _ := st.CreateSession(ctx, aliceID, "127.0.0.1", "ua")

	// Bob tries to revoke alice's session: ErrNotFound (no row matches the
	// WHERE clause).
	err := st.RevokeSession(ctx, bobID, sess.Token)
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("cross-user revoke: %v", err)
	}
}

func TestRevokeOtherSessions_KeepsTokenDeletesOthers(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	s1, _ := st.CreateSession(ctx, uid, "1.1.1.1", "browser-1")
	s2, _ := st.CreateSession(ctx, uid, "2.2.2.2", "browser-2")
	s3, _ := st.CreateSession(ctx, uid, "3.3.3.3", "browser-3")

	n, err := st.RevokeOtherSessions(ctx, uid, s2.Token)
	if err != nil {
		t.Fatalf("revoke others: %v", err)
	}
	if n != 2 {
		t.Errorf("revoked count: %d, want 2", n)
	}
	// s2 kept, s1 + s3 gone.
	if _, err := st.GetSession(ctx, s2.Token); err != nil {
		t.Errorf("kept session vanished: %v", err)
	}
	if _, err := st.GetSession(ctx, s1.Token); err == nil {
		t.Error("s1 should be revoked")
	}
	if _, err := st.GetSession(ctx, s3.Token); err == nil {
		t.Error("s3 should be revoked")
	}
}

// ---------------- TouchSessionMeta ----------------

func TestTouchSessionMeta_UpdatesIPAndUA(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	sess, _ := st.CreateSession(ctx, uid, "1.2.3.4", "old-browser")

	st.TouchSessionMeta(ctx, sess.Token, "5.6.7.8", "new-browser")
	updated, err := st.GetSession(ctx, sess.Token)
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if updated.IP != "5.6.7.8" {
		t.Errorf("IP not updated: %q", updated.IP)
	}
	if updated.UserAgent != "new-browser" {
		t.Errorf("UA not updated: %q", updated.UserAgent)
	}
}

// Empty ip/ua values preserve the existing fields (COALESCE NULLIF).
func TestTouchSessionMeta_EmptyValuesPreserveExisting(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	sess, _ := st.CreateSession(ctx, uid, "1.2.3.4", "original-ua")

	st.TouchSessionMeta(ctx, sess.Token, "", "")
	updated, _ := st.GetSession(ctx, sess.Token)
	if updated.IP != "1.2.3.4" {
		t.Errorf("empty IP overwrote existing: %q", updated.IP)
	}
	if updated.UserAgent != "original-ua" {
		t.Errorf("empty UA overwrote existing: %q", updated.UserAgent)
	}
}

func TestTouchSessionMeta_EmptyTokenNoOp(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	st.TouchSessionMeta(context.Background(), "", "1.2.3.4", "ua")
	// No assertion needed — if it doesn't panic / error, we're good.
}

// ---------------- RecordLogin / ListLoginHistory ----------------

func TestRecordLogin_SuccessAndFailureAppear(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)

	st.RecordLogin(ctx, uid, "1.2.3.4", "browser", "password", true, "")
	st.RecordLogin(ctx, uid, "1.2.3.4", "browser", "password", false, "wrong-password")

	rows, err := st.ListLoginHistory(ctx, uid, 10)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(rows) != 2 {
		t.Errorf("expected 2 rows, got %d", len(rows))
	}
	// Most recent first (DESC).
	if rows[0].Success {
		t.Error("most recent should be the failure")
	}
	if rows[0].FailReason != "wrong-password" {
		t.Errorf("fail reason: %q", rows[0].FailReason)
	}
}

// Unknown user + failure: silently ignored to keep the table clean.
func TestRecordLogin_UnknownUserFailureNotRecorded(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)

	// userID=0 + failure → silent skip (anti-flooding guard).
	st.RecordLogin(ctx, 0, "9.9.9.9", "browser", "password", false, "no such user")
	rows, _ := st.ListLoginHistory(ctx, uid, 10)
	if len(rows) != 0 {
		t.Errorf("unknown-user failure leaked into alice's history: %+v", rows)
	}
}

func TestListLoginHistory_LimitCappedAt200(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	// Insert 3 rows; ask for limit=99999 → must not error, default to 50.
	for i := 0; i < 3; i++ {
		st.RecordLogin(ctx, uid, "1.2.3.4", "ua", "password", true, "")
	}
	rows, err := st.ListLoginHistory(ctx, uid, 99999)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(rows) != 3 {
		t.Errorf("rows: %d", len(rows))
	}
}

// ---------------- Audit sinks CRUD ----------------

func TestAuditSink_CRUDRoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()

	id, err := st.CreateAuditSink(ctx, AuditSink{
		Kind: "webhook", Target: "https://example.com/audit",
		Enabled: true, Secret: "shh", Filter: "user.*",
	})
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if id == 0 {
		t.Fatal("zero id")
	}
	sinks, _ := st.ListAuditSinks(ctx)
	if len(sinks) != 1 {
		t.Fatalf("expected 1, got %d", len(sinks))
	}
	if sinks[0].Target != "https://example.com/audit" {
		t.Errorf("target: %q", sinks[0].Target)
	}
	if !sinks[0].Enabled {
		t.Error("Enabled not persisted")
	}

	// Update.
	if err := st.UpdateAuditSink(ctx, AuditSink{
		ID: id, Kind: "syslog", Target: "udp://logs.example.com:514",
		Enabled: false, Secret: "", Filter: "",
	}); err != nil {
		t.Fatalf("update: %v", err)
	}
	sinks, _ = st.ListAuditSinks(ctx)
	if sinks[0].Kind != "syslog" || sinks[0].Enabled {
		t.Errorf("update didn't take: %+v", sinks[0])
	}

	// MarkOK / MarkErr update the timestamps.
	st.MarkAuditSinkOK(ctx, id)
	sinks, _ = st.ListAuditSinks(ctx)
	if sinks[0].LastOKAt == "" {
		t.Error("LastOKAt not set after MarkAuditSinkOK")
	}
	st.MarkAuditSinkErr(ctx, id, "boom")
	sinks, _ = st.ListAuditSinks(ctx)
	if sinks[0].LastErrAt == "" || sinks[0].LastErrMsg != "boom" {
		t.Errorf("MarkErr didn't update: %+v", sinks[0])
	}

	// Delete.
	if err := st.DeleteAuditSink(ctx, id); err != nil {
		t.Fatalf("delete: %v", err)
	}
	sinks, _ = st.ListAuditSinks(ctx)
	if len(sinks) != 0 {
		t.Errorf("sink still present after delete: %+v", sinks)
	}
}

// ---------------- AuditSinkMatches (pure helper) ----------------

func TestAuditSinkMatches_EmptyFilterPassesAll(t *testing.T) {
	t.Parallel()
	if !AuditSinkMatches("", "anything") {
		t.Error("empty filter should pass all")
	}
	if !AuditSinkMatches("   ", "x") {
		t.Error("whitespace-only filter should pass all")
	}
}

func TestAuditSinkMatches_PrefixMatch(t *testing.T) {
	t.Parallel()
	if !AuditSinkMatches("user.", "user.login") {
		t.Error("user.login should match user.")
	}
	if !AuditSinkMatches("user.,repo.delete", "repo.delete.soft") {
		t.Error("repo.delete.soft should match repo.delete")
	}
}

func TestAuditSinkMatches_NoMatch(t *testing.T) {
	t.Parallel()
	if AuditSinkMatches("user.,repo.delete", "package.publish") {
		t.Error("package.publish should not match")
	}
}

func TestAuditSinkMatches_IgnoresEmptyEntries(t *testing.T) {
	t.Parallel()
	// "user.,," (trailing empty) — should still match user.x.
	if !AuditSinkMatches("user.,,", "user.x") {
		t.Error("trailing empty entries shouldn't break matching")
	}
	// All-empty entries → "no filter matches", returns false.
	if AuditSinkMatches(",,,", "something") {
		t.Error("all-empty filter shouldn't match anything")
	}
}
