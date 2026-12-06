package store

import (
	"context"
	"testing"
)

func TestSetUserPasswordWipesSessions(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "oldpass1234", false)
	sess, _ := st.CreateSession(ctx, uid, "1.1.1.1", "ua")

	if err := st.SetUserPassword(ctx, uid, "newpass1234"); err != nil {
		t.Fatal(err)
	}
	u, _ := st.GetUserByID(ctx, uid)
	if !VerifyPassword("newpass1234", u.PasswordHash) {
		t.Error("new pw should verify")
	}
	if _, err := st.GetSession(ctx, sess.Token); err == nil {
		t.Error("session should be invalidated")
	}
}

func TestSetUserAdminLastAdminGuard(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	admin, _ := st.CreateUser(ctx, "admin", "a@x.com", "password1234", true)
	user, _ := st.CreateUser(ctx, "alice", "alice@x.com", "password1234", false)

	// Promoting alice should work.
	if err := st.SetUserAdmin(ctx, user, true); err != nil {
		t.Fatalf("promote: %v", err)
	}

	// Demoting alice while admin still exists should also work.
	if err := st.SetUserAdmin(ctx, user, false); err != nil {
		t.Fatalf("demote alice: %v", err)
	}

	// Demoting the lone remaining admin must fail.
	if err := st.SetUserAdmin(ctx, admin, false); err == nil {
		t.Error("demoting last admin should fail")
	}
	// Sanity: admin is still admin.
	u, _ := st.GetUserByID(ctx, admin)
	if !u.IsAdmin {
		t.Error("admin should remain admin")
	}
}

func TestDisableTOTPWipesEverything(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	if err := st.SetTOTPSecret(ctx, uid, "SECRETXXX", true); err != nil {
		t.Fatal(err)
	}
	codes, _ := st.GenerateTOTPRecoveryCodes(ctx, uid)
	if len(codes) != 10 {
		t.Fatal("expected 10 codes")
	}

	if err := st.DisableTOTP(ctx, uid); err != nil {
		t.Fatal(err)
	}
	secret, enabled, _ := st.GetTOTP(ctx, uid)
	if secret != "" || enabled {
		t.Errorf("totp not disabled: secret=%q enabled=%v", secret, enabled)
	}
	unused, total := st.CountTOTPRecoveryCodes(ctx, uid)
	if unused != 0 || total != 0 {
		t.Errorf("recovery codes not wiped: unused=%d total=%d", unused, total)
	}
}

func TestSearchUsers(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	st.CreateUser(ctx, "alice", "alice@example.com", "password1234", false)
	st.CreateUser(ctx, "alex", "alex@example.com", "password1234", false)
	st.CreateUser(ctx, "bob", "bob@example.com", "password1234", true)

	// Username substring.
	hits, _ := st.SearchUsers(ctx, "al", 10)
	if len(hits) != 2 {
		t.Errorf("want 2 al* hits, got %d (%+v)", len(hits), hits)
	}
	// Email substring.
	hits, _ = st.SearchUsers(ctx, "bob@", 10)
	if len(hits) != 1 || hits[0].Username != "bob" {
		t.Errorf("bob email lookup: %+v", hits)
	}
	// Empty query → empty result.
	hits, _ = st.SearchUsers(ctx, "", 10)
	if len(hits) != 0 {
		t.Errorf("empty query should return nothing, got %d", len(hits))
	}
	// Limit cap.
	hits, _ = st.SearchUsers(ctx, "@example.com", 100)
	if len(hits) != 3 {
		t.Errorf("want 3 hits, got %d", len(hits))
	}
}
