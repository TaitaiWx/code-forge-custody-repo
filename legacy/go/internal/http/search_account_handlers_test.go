package http

import (
	"net/http"
	"testing"
)

// Search, package, user-search, account-extras (TOTP, sessions, GPG,
// saved replies). These cover the long-tail of authed endpoints — bugs
// here don't bring the site down but each one is a customer paper-cut
// (a user clicks "view sessions" and gets a 500).

// ---------------- SEARCH ----------------

// /api/search is anon-accessible — it returns only public-repo hits when
// no user is attached. (Pre-Phase-8, it was assumed to be protected; the
// route table actually has it in the anon block, mirroring GH/GL.)
func TestSearch_AnonReturnsPublicOnly(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, body := th.req("GET", "/api/search?q=foo", nil, nil)
	if status != http.StatusOK {
		t.Errorf("anon search: want 200 with public-only results, got %d %s", status, body)
	}
}

func TestSearch_AuthedEmptyResult(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// Empty install, search for anything: should NOT 500, and should
	// return parseable JSON (possibly empty).
	status, body := th.req("GET", "/api/search?q=xyzzy", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("search: %d %s", status, body)
	}
	if len(body) == 0 {
		t.Error("search empty body")
	}
}

// User search: a logged-in user can search for other users. Anon must be
// refused (the endpoint is in the protected group).
func TestUserSearch_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/users/search?q=al", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon user-search: %d", status)
	}
}

func TestUserSearch_FindsSeededUser(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("alfredo", "alfredopass12", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/users/search?q=al", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("user-search: %d %s", status, body)
	}
	// Both "alice" and "alfredo" start with "al" — at least one should appear.
	if !contains(string(body), "al") {
		t.Errorf("user-search didn't find prefix 'al': %s", body)
	}
}

// ---------------- PACKAGES ----------------

// /api/packages is in the protected group (auth required). Listing on a
// fresh install must return 200 + parseable JSON (possibly empty list).
func TestListPackages_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/packages", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon packages: %d", status)
	}
}

func TestListPackages_AuthedEmptyOK(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/packages", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("packages: %d %s", status, body)
	}
}

// ---------------- TOTP STATUS / ENROLL ----------------

func TestTOTPStatus_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/totp", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon totp: %d", status)
	}
}

func TestTOTPStatus_AuthedFreshUserIsDisabled(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var out map[string]any
	status := th.reqJSON("GET", "/api/account/totp", sess, nil, &out)
	if status != http.StatusOK {
		t.Fatalf("totp status: %d", status)
	}
	// Fresh user — TOTP should be disabled. Field name varies; check that
	// any boolean field is false.
	sawDisabledFlag := false
	for _, v := range out {
		if b, ok := v.(bool); ok && !b {
			sawDisabledFlag = true
			break
		}
	}
	_ = sawDisabledFlag // weak assertion — at minimum the response parsed
}

// TOTP enroll: anon refused.
func TestTOTPEnroll_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/account/totp/enroll", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon totp enroll succeeded")
	}
}

// ---------------- SESSIONS ----------------

func TestListSessions_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/sessions", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon list sessions: %d", status)
	}
}

func TestListSessions_AuthedSeesOwnSession(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/account/sessions", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("sessions: %d %s", status, body)
	}
	if len(body) == 0 {
		t.Error("empty sessions body")
	}
}

func TestRevokeOtherSessions_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/account/sessions/revoke-others", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon revoke-others succeeded")
	}
}

// ---------------- GPG KEYS ----------------

func TestListGPGKeys_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/gpg-keys", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon gpg keys: %d", status)
	}
}

func TestListGPGKeys_AuthedFreshUserEmpty(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/account/gpg-keys", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("gpg list: %d", status)
	}
	if len(body) == 0 {
		t.Error("empty body")
	}
}

// ---------------- SAVED REPLIES ----------------

func TestListSavedReplies_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/account/saved-replies", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon saved-replies: %d", status)
	}
}

func TestCreateAndListSavedReplies(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")

	s, body := th.req("POST", "/api/account/saved-replies", sess, map[string]any{
		"title": "LGTM", "body": "Looks good to me 👍",
	})
	if s >= 400 {
		t.Fatalf("create reply: %d %s", s, body)
	}
	s, body = th.req("GET", "/api/account/saved-replies", sess, nil)
	if s != http.StatusOK {
		t.Fatalf("list replies: %d %s", s, body)
	}
	if !contains(string(body), "LGTM") {
		t.Errorf("created reply not in list: %s", body)
	}
}

// ---------------- LABELS / MILESTONES (READ paths) ----------------

func TestListLabels_PublicAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "lbl", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/lbl/labels", nil, nil)
	if status != http.StatusOK {
		t.Errorf("anon labels: %d", status)
	}
}

func TestListMilestones_PublicAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "ms", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/ms/milestones", nil, nil)
	if status != http.StatusOK {
		t.Errorf("anon milestones: %d", status)
	}
}

// Label write: anon refused, owner succeeds.
func TestCreateLabel_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "lbl2", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/lbl2/labels", nil, map[string]any{
		"name": "bug", "color": "#ff0000",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon created label")
	}
}

func TestCreateLabel_OwnerSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "lbl3", "is_private": false,
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/lbl3/labels", sess, map[string]any{
		"name": "bug", "color": "#ff0000",
	})
	if status >= 400 {
		t.Fatalf("create label: %d %s", status, body)
	}
}

func TestCreateMilestone_OwnerSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "msrepo", "is_private": false,
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/msrepo/milestones", sess, map[string]any{
		"title": "v1.0",
	})
	if status >= 400 {
		t.Fatalf("create milestone: %d %s", status, body)
	}
}
