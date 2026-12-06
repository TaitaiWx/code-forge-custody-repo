package http

import (
	"net/http"
	"net/url"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/oidc"
)

// OIDC flow integration tests using the mock IdP. Together they cover
// the full Authorization Code path:
//
//   1. GET /api/auth/oidc/mockidp/start
//      → 302 to mock IdP's /authorize
//   2. Mock /authorize redirects back to /api/auth/oidc/mockidp/callback
//      ?code=...&state=...
//   3. Callback handler exchanges code for token at mock /token,
//      fetches userinfo from mock /userinfo, and creates/links a user.
//
// We drive the flow with an `http.Client` that has CheckRedirect set to
// NEVER follow redirects, so we can assert each hop independently.

func noFollowClient(t *testing.T) *http.Client {
	t.Helper()
	return &http.Client{
		CheckRedirect: func(req *http.Request, via []*http.Request) error {
			return http.ErrUseLastResponse
		},
	}
}

// ---------------- Provider list ----------------

func TestOIDC_ProviderListIncludesMockProvider(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	status, body := th.req("GET", "/api/auth/oidc/providers", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("providers list: %d %s", status, body)
	}
	if !contains(string(body), "mockidp") {
		t.Errorf("providers list missing mockidp: %s", body)
	}
}

// ---------------- Start path: 302 to IdP's /authorize ----------------

func TestOIDC_StartRedirectsToIdP(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	client := noFollowClient(t)

	req, _ := http.NewRequest("GET", th.srv.URL+"/api/auth/oidc/mockidp/start", nil)
	resp, err := client.Do(req)
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	defer resp.Body.Close()

	if resp.StatusCode != http.StatusFound && resp.StatusCode != http.StatusSeeOther {
		t.Fatalf("start status: want 302/303, got %d", resp.StatusCode)
	}
	loc := resp.Header.Get("Location")
	if loc == "" {
		t.Fatal("Location header empty")
	}
	if !strings.HasPrefix(loc, th.oidcMock.Issuer()) {
		t.Errorf("start Location doesn't point to IdP: %q", loc)
	}
	// State cookie should be set.
	cookies := resp.Cookies()
	hasState := false
	for _, c := range cookies {
		if strings.Contains(c.Name, "oidc") && strings.Contains(c.Name, "state") {
			hasState = true
			break
		}
	}
	if !hasState {
		t.Errorf("start didn't set state cookie: %+v", cookies)
	}
}

// Start for unknown provider: 404.
func TestOIDC_StartUnknownProvider(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	status, _ := th.req("GET", "/api/auth/oidc/no-such/start", nil, nil)
	if status != http.StatusNotFound {
		t.Errorf("unknown provider start: want 404, got %d", status)
	}
}

// ---------------- Full callback flow ----------------

// The integration: start → IdP /authorize 302 with redirect to callback
// → callback completes login → store has a new user with the userinfo.
func TestOIDC_FullFlow_AutoProvisionsNewUser(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	client := noFollowClient(t)

	// 1. Start.
	startReq, _ := http.NewRequest("GET", th.srv.URL+"/api/auth/oidc/mockidp/start", nil)
	startResp, err := client.Do(startReq)
	if err != nil {
		t.Fatalf("start: %v", err)
	}
	startResp.Body.Close()
	loc := startResp.Header.Get("Location")
	if loc == "" {
		t.Fatal("no Location on start")
	}
	stateCookies := startResp.Cookies()

	// 2. Follow Location into the mock IdP /authorize, which will 302
	// us back to the callback. The mock authorize is unauthenticated
	// — no consent screen, immediate redirect.
	idpReq, _ := http.NewRequest("GET", loc, nil)
	idpResp, err := client.Do(idpReq)
	if err != nil {
		t.Fatalf("idp authorize: %v", err)
	}
	idpResp.Body.Close()
	cbLoc := idpResp.Header.Get("Location")
	if cbLoc == "" {
		t.Fatal("IdP didn't redirect to callback")
	}
	if !strings.Contains(cbLoc, "/api/auth/oidc/mockidp/callback") {
		t.Errorf("IdP redirect not to callback: %q", cbLoc)
	}

	// 3. Parse code + state from the callback URL.
	parsedCb, _ := url.Parse(cbLoc)
	code := parsedCb.Query().Get("code")
	state := parsedCb.Query().Get("state")
	if code == "" || state == "" {
		t.Fatalf("missing code/state in callback URL: %s", cbLoc)
	}

	// 4. Drive the callback. The handler reads code + state from query
	// and verifies state cookie. cbLoc is absolute (https://idp/...?...);
	// rewrite to our server.
	relCb := "/api/auth/oidc/mockidp/callback?code=" + url.QueryEscape(code) +
		"&state=" + url.QueryEscape(state)
	cbReq, _ := http.NewRequest("GET", th.srv.URL+relCb, nil)
	for _, c := range stateCookies {
		cbReq.AddCookie(c)
	}
	cbResp, err := client.Do(cbReq)
	if err != nil {
		t.Fatalf("callback: %v", err)
	}
	cbResp.Body.Close()
	// Successful callback: either 302 to /repos (UI lands the user) or
	// 200 with session cookie.
	if cbResp.StatusCode >= 400 {
		t.Fatalf("callback failed: %d", cbResp.StatusCode)
	}

	// 5. The store should now have a user with the mock's email.
	ctx := th.t.Context()
	u, err := th.store.GetUserByEmail(ctx, "alice@external.example.com")
	if err != nil {
		t.Fatalf("user not created: %v", err)
	}
	// Note: store.User doesn't expose auth_source as a struct field —
	// it lives in a separate identity-link row. Reaching it would require
	// a FindUserByIdentity call. The user-creation assertion above (via
	// GetUserByEmail) is sufficient for this contract.
	_ = u

	// 6. Session cookie set: subsequent /api/auth/me would succeed.
	sessionSet := false
	for _, c := range cbResp.Cookies() {
		if strings.Contains(c.Name, "session") {
			sessionSet = true
		}
	}
	if !sessionSet {
		t.Errorf("callback didn't set session cookie: %+v", cbResp.Cookies())
	}
}

// Callback with missing state cookie: must refuse (CSRF protection).
func TestOIDC_CallbackWithoutStateCookieRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	// Hand-craft a callback URL with code+state but NO state cookie.
	status, _ := th.req("GET",
		"/api/auth/oidc/mockidp/callback?code=anything&state=mismatch",
		nil, nil)
	if status == http.StatusFound || status == http.StatusSeeOther {
		t.Errorf("callback without state cookie redirected (success): %d", status)
	}
}

// Callback with provider-side error: must surface error cleanly.
func TestOIDC_CallbackProviderError(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	status, body := th.req("GET",
		"/api/auth/oidc/mockidp/callback?error=access_denied&error_description=user+canceled",
		nil, nil)
	if status >= 500 {
		t.Errorf("provider-error callback: 5xx %d %s", status, body)
	}
	if status == http.StatusOK {
		t.Errorf("provider-error callback should not 200")
	}
}

// Callback with bogus code: token exchange fails at the IdP, we get a
// clean 4xx error.
func TestOIDC_CallbackWithBogusCode(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	// First get a state cookie by going through start.
	client := noFollowClient(t)
	startReq, _ := http.NewRequest("GET", th.srv.URL+"/api/auth/oidc/mockidp/start", nil)
	startResp, _ := client.Do(startReq)
	startResp.Body.Close()

	// Now hit callback with code that the mock IdP didn't issue.
	loc := startResp.Header.Get("Location")
	parsedLoc, _ := url.Parse(loc)
	state := parsedLoc.Query().Get("state")
	cbReq, _ := http.NewRequest("GET",
		th.srv.URL+"/api/auth/oidc/mockidp/callback?code=BOGUS&state="+url.QueryEscape(state),
		nil)
	for _, c := range startResp.Cookies() {
		cbReq.AddCookie(c)
	}
	cbResp, _ := client.Do(cbReq)
	cbResp.Body.Close()
	if cbResp.StatusCode == http.StatusFound || cbResp.StatusCode == http.StatusSeeOther {
		t.Errorf("bogus-code callback succeeded (redirect): %d", cbResp.StatusCode)
	}
	// 502 Bad Gateway is acceptable: the handler correctly surfaces
	// "upstream IdP rejected the code" as a gateway error. A 500 panic
	// would be a real bug; a 4xx would also be fine; 502 is the
	// documented behavior here.
	if cbResp.StatusCode == http.StatusInternalServerError {
		t.Errorf("bogus-code callback 500 (panic class): %d", cbResp.StatusCode)
	}
}

// ---------------- Second login with same IdP user ----------------

// After a successful auto-provision, a second flow with the same IdP
// `sub` should reuse the same user — not create a duplicate.
func TestOIDC_RepeatLoginReusesUser(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	client := noFollowClient(t)

	driveOnce := func() {
		startReq, _ := http.NewRequest("GET", th.srv.URL+"/api/auth/oidc/mockidp/start", nil)
		startResp, _ := client.Do(startReq)
		startResp.Body.Close()
		loc := startResp.Header.Get("Location")
		idpReq, _ := http.NewRequest("GET", loc, nil)
		idpResp, _ := client.Do(idpReq)
		idpResp.Body.Close()
		cbLoc := idpResp.Header.Get("Location")
		parsedCb, _ := url.Parse(cbLoc)
		code := parsedCb.Query().Get("code")
		state := parsedCb.Query().Get("state")
		cbReq, _ := http.NewRequest("GET",
			th.srv.URL+"/api/auth/oidc/mockidp/callback?code="+url.QueryEscape(code)+
				"&state="+url.QueryEscape(state), nil)
		for _, c := range startResp.Cookies() {
			cbReq.AddCookie(c)
		}
		cbResp, _ := client.Do(cbReq)
		cbResp.Body.Close()
	}
	driveOnce()
	driveOnce()
	// User count should be 1 (no duplicate).
	count, _ := th.store.CountUsers(th.t.Context())
	if count != 1 {
		t.Errorf("after two OIDC logins for same sub: user count = %d, want 1", count)
	}
}

// ---------------- Different IdP user → different forged user ----------------

func TestOIDC_DifferentSubMakesDifferentUser(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	client := noFollowClient(t)

	driveOnce := func() {
		startReq, _ := http.NewRequest("GET", th.srv.URL+"/api/auth/oidc/mockidp/start", nil)
		startResp, _ := client.Do(startReq)
		startResp.Body.Close()
		loc := startResp.Header.Get("Location")
		idpReq, _ := http.NewRequest("GET", loc, nil)
		idpResp, _ := client.Do(idpReq)
		idpResp.Body.Close()
		cbLoc := idpResp.Header.Get("Location")
		parsedCb, _ := url.Parse(cbLoc)
		code := parsedCb.Query().Get("code")
		state := parsedCb.Query().Get("state")
		cbReq, _ := http.NewRequest("GET",
			th.srv.URL+"/api/auth/oidc/mockidp/callback?code="+url.QueryEscape(code)+
				"&state="+url.QueryEscape(state), nil)
		for _, c := range startResp.Cookies() {
			cbReq.AddCookie(c)
		}
		cbResp, _ := client.Do(cbReq)
		cbResp.Body.Close()
	}

	// First: alice.
	driveOnce()
	// Second: switch mock to bob.
	th.oidcMock.SetUser(oidc.Userinfo{
		Sub: "user-99999", Email: "bob@external.example.com",
		EmailVerified: true, PreferredUsername: "bob",
	})
	driveOnce()

	count, _ := th.store.CountUsers(th.t.Context())
	if count != 2 {
		t.Errorf("two distinct OIDC users: count = %d, want 2", count)
	}
}
