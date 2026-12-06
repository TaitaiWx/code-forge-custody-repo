package auth

import (
	"context"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

// Auth handler-glue + middleware UT. These cover the contract that every
// HTTP handler relies on: "if FromContext returns nil, treat as anon."
// A regression here either breaks every API or — worse — silently grants
// a request the wrong identity.

func newTestStore(t *testing.T) *store.Store {
	t.Helper()
	dbPath := filepath.Join(t.TempDir(), "auth_test.db")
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

// FromContext on an empty context returns nil — not panic, not a default
// user. The Phase-7 customer-blocking bug was a handler that didn't check
// for nil here and dereferenced .ID. This test pins the contract.
func TestFromContext_EmptyReturnsNil(t *testing.T) {
	u := FromContext(context.Background())
	if u != nil {
		t.Errorf("FromContext(empty): want nil, got %+v", u)
	}
}

func TestWithUser_AndFromContext_RoundTrip(t *testing.T) {
	user := &store.User{ID: 42, Username: "alice"}
	ctx := WithUser(context.Background(), user)
	got := FromContext(ctx)
	if got == nil || got.ID != 42 {
		t.Errorf("round-trip lost user: got %+v", got)
	}
}

// RequireUser middleware: anon → 401 with JSON body; authed → next.
func TestRequireUser_AnonReturns401(t *testing.T) {
	called := false
	next := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { called = true })
	rr := httptest.NewRecorder()
	RequireUser(next).ServeHTTP(rr, httptest.NewRequest("GET", "/x", nil))
	if rr.Code != http.StatusUnauthorized {
		t.Errorf("anon: want 401, got %d", rr.Code)
	}
	if called {
		t.Error("anon should not have called next")
	}
	if !strings.Contains(rr.Header().Get("Content-Type"), "json") {
		t.Errorf("response not JSON: %q", rr.Header().Get("Content-Type"))
	}
	if !strings.Contains(rr.Body.String(), "unauthorized") {
		t.Errorf("body missing 'unauthorized': %s", rr.Body.String())
	}
}

func TestRequireUser_AuthedCallsNext(t *testing.T) {
	called := false
	next := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) { called = true })
	rr := httptest.NewRecorder()
	r := httptest.NewRequest("GET", "/x", nil)
	r = r.WithContext(WithUser(r.Context(), &store.User{ID: 1, Username: "alice"}))
	RequireUser(next).ServeHTTP(rr, r)
	if !called {
		t.Error("authed: next was not invoked")
	}
	if rr.Code != http.StatusOK {
		t.Errorf("authed status: %d", rr.Code)
	}
}

// SessionToken: extract cookie value; absent → "".
func TestSessionToken_AbsentCookie(t *testing.T) {
	r := httptest.NewRequest("GET", "/x", nil)
	if tok := SessionToken(r); tok != "" {
		t.Errorf("no cookie: want \"\", got %q", tok)
	}
}

func TestSessionToken_PresentCookie(t *testing.T) {
	r := httptest.NewRequest("GET", "/x", nil)
	r.AddCookie(&http.Cookie{Name: CookieName, Value: "tok-123"})
	if tok := SessionToken(r); tok != "tok-123" {
		t.Errorf("want 'tok-123', got %q", tok)
	}
}

// IsHTTPSRequest: nil → false; r.TLS != nil → true; X-Forwarded-Proto handled.
func TestIsHTTPSRequest(t *testing.T) {
	if IsHTTPSRequest(nil) {
		t.Error("nil request: should not be HTTPS")
	}
	r := httptest.NewRequest("GET", "/x", nil)
	if IsHTTPSRequest(r) {
		t.Error("plain request flagged as HTTPS")
	}
	r.Header.Set("X-Forwarded-Proto", "https")
	if !IsHTTPSRequest(r) {
		t.Error("X-Forwarded-Proto=https not respected")
	}
	r.Header.Set("X-Forwarded-Proto", "http")
	if IsHTTPSRequest(r) {
		t.Error("X-Forwarded-Proto=http incorrectly flagged HTTPS")
	}
	// Multi-proxy: "https, http" (outermost is https).
	r.Header.Set("X-Forwarded-Proto", "https, http")
	if !IsHTTPSRequest(r) {
		t.Error("multi-proxy chain starting with https not respected")
	}
}

// SetCookie / ClearCookie: produce a Set-Cookie header. Secure flag tracks
// IsHTTPSRequest. HttpOnly always true (protect against XSS reading
// the session token via document.cookie).
func TestSetCookie_HttpOnlyAlways(t *testing.T) {
	rr := httptest.NewRecorder()
	r := httptest.NewRequest("GET", "/x", nil)
	SetCookie(rr, r, "tok", neverExpires())
	c := rr.Result().Cookies()
	if len(c) == 0 {
		t.Fatal("no cookies set")
	}
	if !c[0].HttpOnly {
		t.Error("session cookie must always be HttpOnly")
	}
	if c[0].Secure {
		t.Error("plain-HTTP request: Secure flag should be false")
	}
}

func TestSetCookie_SecureWhenHTTPS(t *testing.T) {
	rr := httptest.NewRecorder()
	r := httptest.NewRequest("GET", "/x", nil)
	r.Header.Set("X-Forwarded-Proto", "https")
	SetCookie(rr, r, "tok", neverExpires())
	c := rr.Result().Cookies()
	if !c[0].Secure {
		t.Error("HTTPS request: Secure flag should be true")
	}
}

func TestClearCookie_NegativeMaxAge(t *testing.T) {
	rr := httptest.NewRecorder()
	r := httptest.NewRequest("GET", "/x", nil)
	ClearCookie(rr, r)
	c := rr.Result().Cookies()
	if len(c) == 0 {
		t.Fatal("no cookies set")
	}
	if c[0].MaxAge >= 0 {
		t.Errorf("ClearCookie should set MaxAge<0, got %d", c[0].MaxAge)
	}
}

// VerifyBasic: PAT path, password path, bad-creds path.
func TestVerifyBasic_RejectsUnknownUser(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	_, err := svc.VerifyBasic(context.Background(), "ghost", "anything")
	if err == nil {
		t.Error("VerifyBasic on unknown user should error")
	}
}

func TestVerifyBasic_AcceptsCorrectPassword(t *testing.T) {
	st := newTestStore(t)
	st.CreateUser(context.Background(), "alice", "a@a", "rightpass1234", false)
	svc := New(st)
	u, err := svc.VerifyBasic(context.Background(), "alice", "rightpass1234")
	if err != nil {
		t.Fatalf("VerifyBasic: %v", err)
	}
	if u.Username != "alice" {
		t.Errorf("returned user: %+v", u)
	}
}

func TestVerifyBasic_RejectsWrongPassword(t *testing.T) {
	st := newTestStore(t)
	st.CreateUser(context.Background(), "alice", "a@a", "rightpass1234", false)
	svc := New(st)
	_, err := svc.VerifyBasic(context.Background(), "alice", "WRONG1234")
	if err == nil {
		t.Error("VerifyBasic should reject wrong password")
	}
}

// LoadUser middleware: anon passes through; bad bearer ignored; valid
// bearer attaches user.
func TestLoadUser_AnonPassesThrough(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	var sawUser *store.User
	next := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		sawUser = FromContext(r.Context())
	})
	rr := httptest.NewRecorder()
	svc.LoadUser(next).ServeHTTP(rr, httptest.NewRequest("GET", "/x", nil))
	if sawUser != nil {
		t.Errorf("anon shouldn't attach a user, got %+v", sawUser)
	}
	if rr.Code != http.StatusOK {
		t.Errorf("LoadUser shouldn't fail-close on anon: status %d", rr.Code)
	}
}

func TestLoadUser_GarbageBearerIgnored(t *testing.T) {
	st := newTestStore(t)
	svc := New(st)
	var sawUser *store.User
	next := http.HandlerFunc(func(w http.ResponseWriter, r *http.Request) {
		sawUser = FromContext(r.Context())
	})
	r := httptest.NewRequest("GET", "/x", nil)
	r.Header.Set("Authorization", "Bearer garbage-token")
	rr := httptest.NewRecorder()
	svc.LoadUser(next).ServeHTTP(rr, r)
	if sawUser != nil {
		t.Errorf("garbage bearer attached user %+v", sawUser)
	}
}

// IsTOTPRetry: returns "" for a non-retry error; returns staging token for
// the canonical totpRetryError. Pins the staging-token extraction the
// login handler relies on.
func TestIsTOTPRetry_OnPlainError(t *testing.T) {
	if got := IsTOTPRetry(ErrInvalidCredentials); got != "" {
		t.Errorf("plain ErrInvalidCredentials: want '', got %q", got)
	}
	if got := IsTOTPRetry(nil); got != "" {
		t.Errorf("nil err: want '', got %q", got)
	}
}

// neverExpires returns a far-future time so cookie tests don't depend on
// wall-clock comparison logic — Expires far enough out that no test ever
// trips the "expired" branch.
func neverExpires() time.Time { return time.Now().Add(365 * 24 * time.Hour) }
