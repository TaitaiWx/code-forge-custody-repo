package http

import (
	"io"
	"net/http"
	"strings"
	"testing"
)

// Login is the front door. If it doesn't behave correctly under bad creds
// (silently accepts, or 500s, or worse — leaks "user not found" vs "wrong
// password" so an attacker can enumerate accounts), every other auth
// guarantee in the system is theatre. These tests pin the contract.

func TestLogin_RejectsUnknownUser(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("POST", "/api/auth/login", nil, map[string]string{
		"username": "ghost", "password": "whatever12345",
	})
	if status == http.StatusOK {
		t.Fatalf("login as ghost succeeded: %s", body)
	}
	// 401 is correct; reject any 5xx ("server error" leaks that something
	// internal failed) or 200 (silent accept).
	if status >= 500 {
		t.Fatalf("login error path returned 5xx: %d %s", status, body)
	}
}

func TestLogin_RejectsWrongPassword(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "correctpass123", false)
	status, body := th.req("POST", "/api/auth/login", nil, map[string]string{
		"username": "alice", "password": "wrongpass12345",
	})
	if status == http.StatusOK {
		t.Fatalf("wrong password accepted: %s", body)
	}
}

func TestLogin_AcceptsCorrectPassword(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "correctpass123", false)
	status, body := th.req("POST", "/api/auth/login", nil, map[string]string{
		"username": "alice", "password": "correctpass123",
	})
	if status != http.StatusOK {
		t.Fatalf("login failed: %d %s", status, body)
	}
}

// Enumeration safety: unknown-user and wrong-password responses must be
// indistinguishable from the client. Otherwise an attacker can probe
// usernames cheaply.
func TestLogin_NoUsernameEnumeration(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "correctpass123", false)
	unknownStatus, unknownBody := th.req("POST", "/api/auth/login", nil, map[string]string{
		"username": "nobody", "password": "anything12345",
	})
	wrongStatus, wrongBody := th.req("POST", "/api/auth/login", nil, map[string]string{
		"username": "alice", "password": "wrongpass12345",
	})
	if unknownStatus != wrongStatus {
		t.Errorf("status leaks user existence: unknown=%d wrong=%d", unknownStatus, wrongStatus)
	}
	// Body text shouldn't mention "user not found" / "no such user" / similar
	// when failing — the same error string should serve both cases.
	if string(unknownBody) != string(wrongBody) {
		t.Errorf("body differs between unknown vs wrong-pw:\n  unknown: %s\n  wrong:   %s",
			unknownBody, wrongBody)
	}
}

// /api/auth/me with no session must be 401 — not 500, not a "default user", not
// an empty success response. This was the literal vector for the Phase-7
// nil-user crash: handlers that dereferenced `u.ID` without first checking
// whether the request was authenticated.
func TestMe_AnonymousReturns401(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/auth/me", nil, nil)
	if status != http.StatusUnauthorized {
		t.Fatalf("anon /api/auth/me: want 401, got %d %s", status, body)
	}
}

func TestMe_AuthenticatedReturnsCurrentUser(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "correctpass123", false)
	sess := th.loginAs("alice", "correctpass123")

	var out map[string]any
	status := th.reqJSON("GET", "/api/auth/me", sess, nil, &out)
	if status != http.StatusOK {
		t.Fatalf("authed /api/auth/me: want 200, got %d", status)
	}
	if out["username"] != "alice" {
		t.Errorf("expected username=alice, got %v", out["username"])
	}
	// Sanity: snake_case wire format (no leaked Go field names).
	for k := range out {
		for _, c := range k {
			if c >= 'A' && c <= 'Z' {
				t.Errorf("/api/auth/me key %q has uppercase — wire format regression", k)
			}
		}
	}
}

// Logout invalidates the session — a subsequent /api/auth/me must be 401.
func TestLogout_InvalidatesSession(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "correctpass123", false)
	sess := th.loginAs("alice", "correctpass123")

	// Pre-condition: session works.
	if s, _ := th.req("GET", "/api/auth/me", sess, nil); s != 200 {
		t.Fatalf("pre-logout /api/auth/me not 200: %d", s)
	}

	status, body := th.req("POST", "/api/auth/logout", sess, nil)
	if status >= 400 {
		t.Fatalf("logout failed: %d %s", status, body)
	}

	// Same cookie jar should now 401.
	postStatus, _ := th.req("GET", "/api/auth/me", sess, nil)
	if postStatus != http.StatusUnauthorized {
		t.Errorf("post-logout /api/auth/me: want 401, got %d", postStatus)
	}
}

// CSRF: a mutation request without the X-CSRF-Token header should be
// refused even if the session cookie is present. Otherwise a logged-in
// user clicking a malicious link can be tricked into creating a repo /
// changing settings cross-origin.
func TestCSRF_MutationWithoutTokenIsRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "correctpass123", false)
	sess := th.loginAs("alice", "correctpass123")

	// Manually issue a POST WITHOUT the X-CSRF-Token header.
	body := `{"name":"r","is_private":false}`
	r, _ := http.NewRequest("POST", th.srv.URL+"/api/repos", strings.NewReader(body))
	r.Header.Set("Content-Type", "application/json")
	r.Header.Set("Cookie", sess.cookieJar)
	// Deliberately omit X-CSRF-Token.
	resp, err := http.DefaultClient.Do(r)
	if err != nil {
		t.Fatalf("do: %v", err)
	}
	defer resp.Body.Close()
	_, _ = io.Copy(io.Discard, resp.Body)

	if resp.StatusCode != http.StatusForbidden && resp.StatusCode != http.StatusBadRequest {
		t.Errorf("CSRF-missing POST returned %d, want 403/400", resp.StatusCode)
	}
}
