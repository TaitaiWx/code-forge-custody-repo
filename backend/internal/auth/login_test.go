package auth

import (
	"context"
	"errors"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
)

// Service.Login and Service.LoginExternal flow tests. These exercise:
//   - Local password happy path (returns session)
//   - Wrong-password rejection
//   - Unknown-user rejection
//   - LDAP fallback path (NOT tested — needs LDAP mock; documented gap)
//   - OIDC auto-provision via LoginExternal
//   - OIDC email-link path (existing local user gets identity attached)
//   - OIDC second login uses existing identity

// ---------------- Login (local password) ----------------

func TestLogin_LocalPassword_HappyPath(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	svc := New(st)

	sess, u, staging, err := svc.Login(ctx, "alice", "alicepass1234", "127.0.0.1", "test-ua")
	if err != nil {
		t.Fatalf("login: %v", err)
	}
	if u == nil || u.Username != "alice" {
		t.Errorf("user: %+v", u)
	}
	if sess == nil || sess.Token == "" {
		t.Error("session not created")
	}
	if staging != "" {
		t.Errorf("staging should be empty (no TOTP): %q", staging)
	}
}

func TestLogin_WrongPasswordReturnsInvalidCredentials(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	st.CreateUser(ctx, "alice", "a@x.com", "rightpass1234", false)
	svc := New(st)

	_, _, _, err := svc.Login(ctx, "alice", "WRONG1234", "ip", "ua")
	if !errors.Is(err, ErrInvalidCredentials) {
		t.Errorf("wrong password: want ErrInvalidCredentials, got %v", err)
	}
}

func TestLogin_UnknownUserReturnsInvalidCredentials(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	_, _, _, err := svc.Login(context.Background(), "ghost", "anything12345", "ip", "ua")
	if !errors.Is(err, ErrInvalidCredentials) {
		t.Errorf("unknown user: want ErrInvalidCredentials, got %v", err)
	}
}

// Login does NOT differentiate between unknown-user and wrong-password
// at the API surface (both return the same error). The HTTP handler that
// wraps Login pins the byte-identical response in TestLogin_NoUsername
// Enumeration in http_test — Service.Login just needs to return the
// canonical sentinel, which we verify here.
func TestLogin_DoesNotRevealWhetherUserExists(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	st.CreateUser(ctx, "alice", "a@x.com", "rightpass1234", false)
	svc := New(st)

	_, _, _, errUnknown := svc.Login(ctx, "ghost", "any1234567", "", "")
	_, _, _, errWrong := svc.Login(ctx, "alice", "wrong1234567", "", "")
	if errUnknown == nil || errWrong == nil {
		t.Fatal("expected both to error")
	}
	if errUnknown.Error() != errWrong.Error() {
		t.Errorf("error text leaks user existence: %q vs %q",
			errUnknown.Error(), errWrong.Error())
	}
}

// After Login succeeds: a side effect should be a recorded login event.
// We don't have direct access to login history; just verify CreateSession
// produced a session token usable for subsequent calls.
func TestLogin_RecordsSessionRoundTripable(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	svc := New(st)

	sess, _, _, _ := svc.Login(ctx, "alice", "alicepass1234", "1.1.1.1", "ua")
	// Fetch the session back via store.
	got, err := st.GetSession(ctx, sess.Token)
	if err != nil {
		t.Fatalf("session lookup: %v", err)
	}
	if got.UserID != sess.UserID {
		t.Errorf("session user mismatch: %d vs %d", got.UserID, sess.UserID)
	}
}

// ---------------- LoginExternal (OIDC / SAML) ----------------

func TestLoginExternal_AutoProvisionsNewUser(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	svc := New(st)
	sess, u, err := svc.LoginExternal(ctx, "google-oidc", "sub-12345",
		"alice@x.com", "alice", "1.1.1.1", "ua")
	if err != nil {
		t.Fatalf("LoginExternal: %v", err)
	}
	if u == nil {
		t.Fatal("nil user")
	}
	if u.Email != "alice@x.com" {
		t.Errorf("email lost: %q", u.Email)
	}
	if sess == nil || sess.Token == "" {
		t.Error("session not created")
	}
}

// Existing local user → OIDC login with same email links the identity,
// doesn't create a second user row.
func TestLoginExternal_LinksToExistingLocalUserByEmail(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	// Seed a local-only user.
	localID, err := st.CreateUser(ctx, "alice", "alice@x.com", "alicepass1234", false)
	if err != nil {
		t.Fatalf("seed local: %v", err)
	}
	svc := New(st)

	_, u, err := svc.LoginExternal(ctx, "google-oidc", "sub-99",
		"alice@x.com", "alice", "ip", "ua")
	if err != nil {
		t.Fatalf("LoginExternal: %v", err)
	}
	if u.ID != localID {
		t.Errorf("LoginExternal created a new user instead of linking: got %d, want %d",
			u.ID, localID)
	}

	// Total user count should still be 1.
	count, _ := st.CountUsers(ctx)
	if count != 1 {
		t.Errorf("user count after external link: want 1, got %d", count)
	}
}

// Second OIDC login with same (provider, sub) reuses the linked user.
func TestLoginExternal_SecondLoginReusesLinkedUser(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	svc := New(st)

	_, u1, _ := svc.LoginExternal(ctx, "g", "sub-1", "a@x", "alice", "", "")
	_, u2, _ := svc.LoginExternal(ctx, "g", "sub-1", "a@x", "alice", "", "")
	if u1.ID != u2.ID {
		t.Errorf("second login created a new user: %d vs %d", u1.ID, u2.ID)
	}
	count, _ := st.CountUsers(ctx)
	if count != 1 {
		t.Errorf("count after repeat login: want 1, got %d", count)
	}
}

// Different (provider, sub) but same email: should still link to same user.
func TestLoginExternal_DifferentProviderSameEmailLinks(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	svc := New(st)
	_, u1, _ := svc.LoginExternal(ctx, "google", "g-1", "a@x", "alice", "", "")
	_, u2, _ := svc.LoginExternal(ctx, "okta", "o-1", "a@x", "alice", "", "")
	if u1.ID != u2.ID {
		t.Errorf("two providers, one email: created 2 users %d vs %d", u1.ID, u2.ID)
	}
}

// ---------------- LoginExternalOIDC (email_verified gating) ----------------

func TestLoginExternalOIDC_VerifiedEmailLinksExistingUser(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	localID, err := st.CreateUser(ctx, "alice", "alice@x.com", "alicepass1234", false)
	if err != nil {
		t.Fatalf("seed local: %v", err)
	}
	svc := New(st)
	_, u, err := svc.LoginExternalOIDC(ctx, "oidc:g", "sub-1", "alice@x.com", true, "alice", "", "")
	if err != nil {
		t.Fatalf("LoginExternalOIDC: %v", err)
	}
	if u.ID != localID {
		t.Errorf("verified email did not link: got %d, want %d", u.ID, localID)
	}
}

// An IdP that lets users self-assert an unverified address must not be able
// to take over an existing local account with that address.
func TestLoginExternalOIDC_UnverifiedEmailTakenIsRejected(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	if _, err := st.CreateUser(ctx, "alice", "alice@x.com", "alicepass1234", false); err != nil {
		t.Fatalf("seed local: %v", err)
	}
	svc := New(st)
	for _, email := range []string{"alice@x.com", "ALICE@X.COM"} {
		sess, u, err := svc.LoginExternalOIDC(ctx, "oidc:g", "attacker", email, false, "mallory", "", "")
		if !errors.Is(err, ErrExternalEmailInUse) {
			t.Fatalf("%s: err = %v, want ErrExternalEmailInUse", email, err)
		}
		if sess != nil || u != nil {
			t.Errorf("%s: rejected login still returned session/user", email)
		}
	}
	if _, err := st.FindUserByIdentity(ctx, "oidc:g", "attacker"); err == nil {
		t.Error("identity was linked despite unverified email")
	}
	if count, _ := st.CountUsers(ctx); count != 1 {
		t.Errorf("user count = %d, want 1", count)
	}
}

func TestLoginExternalOIDC_UnverifiedEmailFreeProvisions(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	svc := New(st)
	_, u, err := svc.LoginExternalOIDC(ctx, "oidc:g", "sub-1", "new@x.com", false, "newbie", "", "")
	if err != nil {
		t.Fatalf("LoginExternalOIDC: %v", err)
	}
	if u.Email != "new@x.com" {
		t.Errorf("email = %q", u.Email)
	}
	// The identity is now linked, so a repeat login (still unverified) reuses it.
	_, u2, err := svc.LoginExternalOIDC(ctx, "oidc:g", "sub-1", "new@x.com", false, "newbie", "", "")
	if err != nil || u2.ID != u.ID {
		t.Errorf("repeat login: err=%v user=%v, want same user %d", err, u2, u.ID)
	}
}

// ---------------- Logout ----------------

func TestLogout_RemovesSession(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	svc := New(st)
	sess, _, _, _ := svc.Login(ctx, "alice", "alicepass1234", "ip", "ua")

	if err := svc.Logout(ctx, sess.Token); err != nil {
		t.Fatalf("Logout: %v", err)
	}
	// Session should be gone.
	if _, err := st.GetSession(ctx, sess.Token); err == nil {
		t.Error("session still valid after Logout")
	}
}

// ---------------- LDAP-disabled fallback ----------------

// Default service: LDAPEnabled() is false; bad-credentials path is
// returned without attempting LDAP. (LDAP-enabled path requires a mock
// LDAP server; out of scope for UT — covered separately.)
func TestLDAPEnabled_DefaultsFalse(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	if svc.LDAPEnabled() {
		t.Error("LDAPEnabled true on default service")
	}
}

// VerifyBasic accepts a PAT in place of password. Test that path
// (independent of Login above, which only handles password).
func TestVerifyBasic_PATAccepted(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	tok, _, err := st.CreateToken(ctx, uid, "ci", "repo")
	if err != nil {
		t.Fatalf("create PAT: %v", err)
	}
	svc := New(st)
	// Username is ignored when PAT is supplied.
	u, err := svc.VerifyBasic(ctx, "doesnt-matter", tok)
	if err != nil {
		t.Fatalf("VerifyBasic with PAT: %v", err)
	}
	if u.ID != uid {
		t.Errorf("PAT verified to wrong user: %d", u.ID)
	}
}

// Empty PAT + empty username → invalid creds.
func TestVerifyBasic_EmptyEverythingRejected(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	_, err := svc.VerifyBasic(context.Background(), "", "")
	if err == nil {
		t.Error("empty creds: expected error")
	}
}

// ---------------- Compile-time sanity: store.Session has Token + UserID ----------------

func TestStoreSession_FieldNames(t *testing.T) {
	// This is a compile-time guard: if store.Session loses Token/UserID,
	// auth_test.go won't compile. Putting it here as an explicit test
	// surfaces the contract in test output.
	var s store.Session
	_ = s.Token
	_ = s.UserID
}
