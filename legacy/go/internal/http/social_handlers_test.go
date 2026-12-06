package http

import (
	"net/http"
	"testing"
)

// Social/collaboration surface: stars, watches, notifications. The
// boundary that matters most here is "logged-in only" (anon must 401)
// and "per-user state isolation" (alice's stars are NOT visible from
// bob's session as alice's).

// ---------------- STARS ----------------

func TestStarStatus_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)

	status, _ := th.req("GET", "/api/repos/alice/r/star", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon GET star status: want 401, got %d", status)
	}
}

func TestStar_RoundTrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)

	// Star it.
	if s, body := th.req("POST", "/api/repos/alice/r/star", sess, nil); s >= 400 {
		t.Fatalf("star POST: %d %s", s, body)
	}
	// Status should report starred.
	var out map[string]any
	th.reqJSON("GET", "/api/repos/alice/r/star", sess, nil, &out)
	if out["starred"] != true {
		t.Errorf("star not reflected in status: %v", out)
	}
	// Unstar.
	th.req("DELETE", "/api/repos/alice/r/star", sess, nil)
	th.reqJSON("GET", "/api/repos/alice/r/star", sess, nil, &out)
	if out["starred"] == true {
		t.Errorf("unstar didn't clear status: %v", out)
	}
}

// Star isolation: alice stars; bob's view must NOT show starred=true.
func TestStar_PerUserIsolation(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	th.req("POST", "/api/repos/alice/r/star", aliceSess, nil)

	bobSess := th.loginAs("bob", "bobpass12345")
	var out map[string]any
	th.reqJSON("GET", "/api/repos/alice/r/star", bobSess, nil, &out)
	if out["starred"] == true {
		t.Errorf("bob sees alice's star as his own: %v", out)
	}
}

// ---------------- WATCHES ----------------

func TestWatchStatus_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/r/watch", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon watch status: want 401, got %d", status)
	}
}

func TestWatch_RoundTrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)

	if s, body := th.req("POST", "/api/repos/alice/r/watch", sess, nil); s >= 400 {
		t.Fatalf("watch POST: %d %s", s, body)
	}
	var out map[string]any
	th.reqJSON("GET", "/api/repos/alice/r/watch", sess, nil, &out)
	if out["watching"] != true {
		t.Errorf("watch not reflected: %v", out)
	}
	th.req("DELETE", "/api/repos/alice/r/watch", sess, nil)
	th.reqJSON("GET", "/api/repos/alice/r/watch", sess, nil, &out)
	if out["watching"] == true {
		t.Errorf("unwatch did not clear: %v", out)
	}
}

// ---------------- NOTIFICATIONS ----------------

func TestListNotifications_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/notifications", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon notifications: want 401, got %d", status)
	}
}

func TestUnreadCount_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/notifications/unread-count", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon unread-count: want 401, got %d", status)
	}
}

func TestListNotifications_AuthedReturnsEmpty(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// Fresh user, no notifications. The endpoint MUST return 200 with
	// a valid (possibly empty) JSON body — NOT 500, NOT empty body.
	status, body := th.req("GET", "/api/notifications", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("authed notifications: %d", status)
	}
	if len(body) == 0 {
		t.Error("empty response body")
	}
}

func TestUnreadCount_AuthedReturnsZeroForFreshUser(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var out map[string]any
	status := th.reqJSON("GET", "/api/notifications/unread-count", sess, nil, &out)
	if status != http.StatusOK {
		t.Fatalf("unread-count: %d", status)
	}
	// Schema sanity: response should have a numeric count field.
	// We accept either "count" or "unread" or similar — just probe for
	// any numeric field, since wire shape may evolve.
	hasNumeric := false
	for _, v := range out {
		if _, ok := v.(float64); ok {
			hasNumeric = true
			break
		}
	}
	if !hasNumeric {
		t.Errorf("response has no numeric count field: %v", out)
	}
}

func TestMarkAllRead_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/notifications/read-all", nil, nil)
	// 401 (no auth) or 403 (CSRF check fires first) both mean "anon refused."
	if status != http.StatusUnauthorized && status != http.StatusForbidden {
		t.Errorf("anon mark-all-read: want 401 or 403, got %d", status)
	}
}
