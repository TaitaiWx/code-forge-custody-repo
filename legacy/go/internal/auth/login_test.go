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

func TestLoginSSOProvisionsAndReusesIssuerSubject(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	svc := New(st)
	claim := store.SSOIdentityClaim{
		Provider: "oidc:enterprise", Issuer: "https://identity.example.test", Subject: "first",
		Email: "alice@example.test", PreferredUsername: "alice",
	}
	session, original, err := svc.LoginSSO(ctx, claim, "192.0.2.2", "browser", nil)
	if err != nil || session == nil || original.Email != claim.Email {
		t.Fatalf("initial login: %v", err)
	}
	claim.Email = "new-address@example.test"
	if _, user, err := svc.LoginSSO(ctx, claim, "192.0.2.2", "browser", nil); err != nil || user.ID != original.ID {
		t.Fatalf("repeat login did not use subject: %v", err)
	}
	claim.Issuer = "https://replacement.example.test"
	if session, _, err := svc.LoginSSO(ctx, claim, "", "", nil); !errors.Is(err, store.ErrExternalIdentityUnavailable) || session != nil {
		t.Fatalf("replacement issuer resolved an old identity: %v", err)
	}
}

func TestLoginSSOExistingEmailRequiresExplicitBinding(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	if _, err := st.CreateUser(ctx, "alice", "alice@example.test", "alicepass1234", false); err != nil {
		t.Fatal(err)
	}
	svc := New(st)
	for _, provider := range []string{"oidc:enterprise", "saml:enterprise"} {
		claim := store.SSOIdentityClaim{Provider: provider, Issuer: "https://identity.example.test",
			Subject: "new-subject", Email: "ALICE@EXAMPLE.TEST", PreferredUsername: "alice"}
		session, user, err := svc.LoginSSO(ctx, claim, "", "", nil)
		if !errors.Is(err, store.ErrExternalEmailInUse) || session != nil || user != nil {
			t.Fatalf("%s: email issued a session without explicit account binding: %v", provider, err)
		}
	}
	if count, _ := st.CountUsers(ctx); count != 1 {
		t.Errorf("user count = %d, want 1", count)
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
