package auth

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

// Soft-deleted (trashed) users must not authenticate through any path:
// password login, git Basic (password or PAT), session cookie, bearer PAT,
// a 2FA login already in flight, or SSO. Restoring the account re-enables
// password login; sessions and tokens revoked at delete time stay revoked.

func loadUserVia(t *testing.T, svc *Service, setup func(r *http.Request)) *store.User {
	t.Helper()
	var saw *store.User
	next := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		saw = FromContext(r.Context())
	})
	r := httptest.NewRequest("GET", "/x", nil)
	setup(r)
	svc.LoadUser(next).ServeHTTP(httptest.NewRecorder(), r)
	return saw
}

func TestDeletedUser_AllAuthPathsRejected(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	ctx := context.Background()
	const pw = "alicepass1234"
	uid, err := st.CreateUser(ctx, "alice", "alice@x.com", pw, false)
	if err != nil {
		t.Fatal(err)
	}
	pat, _, err := st.CreateToken(ctx, uid, "ci", "*")
	if err != nil {
		t.Fatal(err)
	}
	sess, _, _, err := svc.Login(ctx, "alice", pw, "1.2.3.4", "ua")
	if err != nil {
		t.Fatalf("pre-delete login: %v", err)
	}
	if err := st.LinkIdentity(ctx, uid, "oidc:corp", "alice-sub", "alice@x.com"); err != nil {
		t.Fatal(err)
	}
	staging := stageTestTOTP(t, svc, uid, time.Now().Add(TwoFactorTTL))

	if err := st.SoftDeleteUser(ctx, uid); err != nil {
		t.Fatalf("soft delete: %v", err)
	}

	if _, _, _, err := svc.Login(ctx, "alice", pw, "1.2.3.4", "ua"); !errors.Is(err, ErrInvalidCredentials) {
		t.Errorf("password login: err = %v, want ErrInvalidCredentials", err)
	}
	if _, err := svc.VerifyBasic(ctx, "alice", pw); err == nil {
		t.Error("git Basic with password accepted for deleted user")
	}
	if _, err := svc.VerifyBasic(ctx, "alice", pat); err == nil {
		t.Error("git Basic with PAT accepted for deleted user")
	}
	if u := loadUserVia(t, svc, func(r *http.Request) {
		r.AddCookie(&http.Cookie{Name: CookieName, Value: sess.Token})
	}); u != nil {
		t.Error("session cookie still resolves for deleted user")
	}
	if u := loadUserVia(t, svc, func(r *http.Request) {
		r.Header.Set("Authorization", "Bearer "+pat)
	}); u != nil {
		t.Error("bearer PAT still resolves for deleted user")
	}
	if _, _, err := svc.CompleteTOTPLogin(ctx, staging, "000000"); !errors.Is(err, ErrTOTPInvalid) {
		t.Errorf("in-flight TOTP login: err = %v, want invalidated challenge", err)
	}
	// SSO via the linked identity, and via an unlinked identity whose
	// (verified) email matches the trashed account: both refused, and no
	// replacement account is provisioned.
	if _, _, err := svc.LoginSSO(ctx, store.SSOIdentityClaim{Provider: "oidc:corp", Issuer: "https://oidc.example.test", Subject: "alice-sub", Email: "alice@x.com"}, "", "", nil); !errors.Is(err, store.ErrExternalAccountDisabled) {
		t.Errorf("SSO via linked identity: err = %v, want store.ErrExternalAccountDisabled", err)
	}
	if _, _, err := svc.LoginSSO(ctx, store.SSOIdentityClaim{Provider: "saml:corp", Issuer: "https://saml.example.test", Subject: "other-sub", Email: "alice@x.com"}, "", "", nil); !errors.Is(err, store.ErrExternalAccountDisabled) {
		t.Errorf("SSO via matching email: err = %v, want store.ErrExternalAccountDisabled", err)
	}
	if n, _ := st.CountUsers(ctx); n != 1 {
		t.Errorf("user count = %d, want 1 (SSO must not provision a replacement)", n)
	}

	// Restore: password works again; revoked bearer credentials don't.
	if err := st.RestoreUser(ctx, uid); err != nil {
		t.Fatalf("restore: %v", err)
	}
	if _, _, _, err := svc.Login(ctx, "alice", pw, "1.2.3.4", "ua"); err != nil {
		t.Errorf("password login after restore: %v", err)
	}
	if _, _, err := svc.LoginSSO(ctx, store.SSOIdentityClaim{Provider: "oidc:corp", Issuer: "https://oidc.example.test", Subject: "alice-sub", Email: "alice@x.com"}, "", "", nil); err != nil {
		t.Errorf("SSO after restore: %v", err)
	}
	if u := loadUserVia(t, svc, func(r *http.Request) {
		r.AddCookie(&http.Cookie{Name: CookieName, Value: sess.Token})
	}); u != nil {
		t.Error("session revoked at delete time came back after restore")
	}
	if _, err := st.FindUserByToken(ctx, pat); err == nil {
		t.Error("PAT revoked at delete time came back after restore")
	}
}
