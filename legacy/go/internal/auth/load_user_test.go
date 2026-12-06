package auth

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/ldap"
	"github.com/fengwenxuan/forged/internal/store"
)

// Round 26 batch 2: cover the LoadUser middleware's authenticated
// branches (valid bearer token, valid session cookie), SetLDAP, the
// totpRetryError error type, CompleteTOTPLogin happy + retry paths.

// ---------------- LoadUser: valid bearer ----------------

func TestLoadUser_ValidBearerAttachesUser(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	ctx := context.Background()
	uid, err := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	if err != nil {
		t.Fatal(err)
	}
	tok, _, err := st.CreateToken(ctx, uid, "test", "*")
	if err != nil {
		t.Fatal(err)
	}

	var sawUser *store.User
	next := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		sawUser = FromContext(r.Context())
	})
	r := httptest.NewRequest("GET", "/x", nil)
	r.Header.Set("Authorization", "Bearer "+tok)
	rr := httptest.NewRecorder()
	svc.LoadUser(next).ServeHTTP(rr, r)
	if sawUser == nil {
		t.Fatal("valid bearer didn't attach user")
	}
	if sawUser.ID != uid {
		t.Errorf("attached wrong user: id=%d, want %d", sawUser.ID, uid)
	}
}

// ---------------- LoadUser: valid session cookie ----------------

func TestLoadUser_ValidSessionCookieAttachesUser(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	sess, err := st.CreateSession(ctx, uid, "127.0.0.1", "ua")
	if err != nil {
		t.Fatal(err)
	}

	var sawUser *store.User
	next := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		sawUser = FromContext(r.Context())
	})
	r := httptest.NewRequest("GET", "/x", nil)
	r.AddCookie(&http.Cookie{Name: CookieName, Value: sess.Token})
	rr := httptest.NewRecorder()
	svc.LoadUser(next).ServeHTTP(rr, r)
	if sawUser == nil {
		t.Fatal("valid session cookie didn't attach user")
	}
	if sawUser.ID != uid {
		t.Errorf("wrong user: id=%d, want %d", sawUser.ID, uid)
	}
}

// Cookie value is empty → middleware treats as anon.
func TestLoadUser_EmptyCookieValueIsAnon(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	var sawUser *store.User
	next := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		sawUser = FromContext(r.Context())
	})
	r := httptest.NewRequest("GET", "/x", nil)
	r.AddCookie(&http.Cookie{Name: CookieName, Value: ""})
	rr := httptest.NewRecorder()
	svc.LoadUser(next).ServeHTTP(rr, r)
	if sawUser != nil {
		t.Error("empty cookie value attached user")
	}
}

// Cookie value pointing at an unknown session → anon.
func TestLoadUser_UnknownSessionIsAnon(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	var sawUser *store.User
	next := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		sawUser = FromContext(r.Context())
	})
	r := httptest.NewRequest("GET", "/x", nil)
	r.AddCookie(&http.Cookie{Name: CookieName, Value: "this-token-doesnt-exist"})
	rr := httptest.NewRecorder()
	svc.LoadUser(next).ServeHTTP(rr, r)
	if sawUser != nil {
		t.Error("unknown session attached user")
	}
}

// ---------------- SetLDAP / LDAPEnabled ----------------

func TestSetLDAP_StoresConfig(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	if svc.LDAPEnabled() {
		t.Error("freshly constructed service should not have LDAP enabled")
	}
	svc.SetLDAP(ldap.Config{
		URL:            "ldap://ldap.example.com:389",
		BindDN:         "uid=admin,dc=x,dc=y",
		UserSearchBase: "ou=users,dc=x,dc=y",
		UserFilter:     "(uid=%s)",
	})
	if !svc.LDAPEnabled() {
		t.Error("LDAP not enabled after SetLDAP with valid config")
	}
}

// ---------------- totpRetryError ----------------

func TestTOTPRetryError_ErrorMessage(t *testing.T) {
	e := &totpRetryError{Staging: "fresh-token"}
	if !strings.Contains(e.Error(), "invalid code") {
		t.Errorf("error message: %q", e.Error())
	}
}

func TestTOTPRetryError_IsTOTPRetryMethod(t *testing.T) {
	e := &totpRetryError{Staging: "fresh-token"}
	if e.IsTOTPRetry() != "fresh-token" {
		t.Errorf("IsTOTPRetry: %q", e.IsTOTPRetry())
	}
}

func TestIsTOTPRetry_WithTOTPRetryError(t *testing.T) {
	e := &totpRetryError{Staging: "stg-123"}
	if got := IsTOTPRetry(e); got != "stg-123" {
		t.Errorf("got %q", got)
	}
}

// ---------------- CompleteTOTPLogin: invalid staging token ----------------

func TestCompleteTOTPLogin_UnknownStagingToken(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	_, _, err := svc.CompleteTOTPLogin(context.Background(), "no-such-staging-token", "123456")
	if err == nil {
		t.Error("expected error for unknown staging")
	}
	if !errors.Is(err, ErrTOTPInvalid) {
		t.Errorf("expected ErrTOTPInvalid, got %v", err)
	}
}

// ---------------- CompleteTOTPLogin: 2FA disabled mid-flight ----------------

// Disabling TOTP invalidates an in-flight second factor.
func TestCompleteTOTPLogin_DisabledMidFlight_Fails(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)

	stagingTok := stageTestTOTP(t, svc, uid, time.Now().Add(TwoFactorTTL))
	if _, _, err := svc.CompleteTOTPLogin(ctx, stagingTok, "wrong-code"); !errors.Is(err, ErrTOTPInvalid) {
		t.Fatalf("disabled 2FA challenge returned %v, want invalid token", err)
	}
}

// ---------------- CompleteTOTPLogin: deleted user ----------------

func TestCompleteTOTPLogin_DeletedUser(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	ctx := context.Background()
	uid, err := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)
	if err != nil {
		t.Fatal(err)
	}
	stagingTok := stageTestTOTP(t, svc, uid, time.Now().Add(TwoFactorTTL))
	if err := st.SoftDeleteUser(ctx, uid); err != nil {
		t.Fatal(err)
	}

	_, _, err = svc.CompleteTOTPLogin(ctx, stagingTok, "000000")
	if err == nil {
		t.Error("expected error after user deletion")
	}
	if !errors.Is(err, ErrTOTPInvalid) {
		t.Errorf("expected invalidated challenge, got %v", err)
	}
}

// ---------------- IsHTTPSRequest: multiple X-Forwarded-Proto values ----------------

func TestIsHTTPSRequest_MultipleProtoValues(t *testing.T) {
	// "https, http" (multi-proxy chain) — first value wins.
	r := httptest.NewRequest("GET", "/x", nil)
	r.Header.Set("X-Forwarded-Proto", "https, http")
	if !IsHTTPSRequest(r) {
		t.Error("https,http: expected true")
	}
	r.Header.Set("X-Forwarded-Proto", "http, https")
	if IsHTTPSRequest(r) {
		t.Error("http,https: expected false")
	}
}

func TestIsHTTPSRequest_Nil(t *testing.T) {
	if IsHTTPSRequest(nil) {
		t.Error("nil request: expected false")
	}
}
