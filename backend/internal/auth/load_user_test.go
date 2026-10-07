package auth

import (
	"context"
	"errors"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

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

// If TOTP gets disabled between step 1 and step 2, the second-step
// completion shouldn't crash. The code says "degrade to plain login"
// but still requires the code to be valid (it won't VerifyCode against
// an empty secret).
func TestCompleteTOTPLogin_DisabledMidFlight_Fails(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)

	// Stage a token (simulating mid-flight). The staging is a package-
	// level singleton accessed via totpStaging.stage.
	stagingTok := totpStaging.stage(uid, "127.0.0.1", "ua")

	// User has NO TOTP secret → secret = "". VerifyCode("", "anything", _)
	// will fail. CompleteTOTPLogin returns totpRetryError with a fresh
	// staging token.
	_, _, err := svc.CompleteTOTPLogin(ctx, stagingTok, "wrong-code")
	if err == nil {
		t.Fatal("expected retry error")
	}
	if IsTOTPRetry(err) == "" {
		t.Errorf("expected retry token, got plain err %v", err)
	}
}

// ---------------- CompleteTOTPLogin: deleted user ----------------

func TestCompleteTOTPLogin_DeletedUser(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "alicepass1234", false)

	stagingTok := totpStaging.stage(uid, "1.2.3.4", "ua")
	// Hard-delete the user via raw SQL (HardDeleteUser doesn't exist, but
	// SoftDeleteUser + then deleting from users wholesale via direct SQL
	// would be heavy — use a non-existent uid instead by staging with one
	// that never existed).
	_, _ = st.GetUserByID(ctx, uid) // ensure it exists first
	// Stage with a userID that doesn't exist so GetUserByID returns error.
	stagingTok = totpStaging.stage(999_999_999, "1.2.3.4", "ua")

	_, _, err := svc.CompleteTOTPLogin(ctx, stagingTok, "000000")
	if err == nil {
		t.Error("expected error after user deletion")
	}
	if !errors.Is(err, ErrInvalidCredentials) {
		t.Errorf("expected ErrInvalidCredentials, got %v", err)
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
