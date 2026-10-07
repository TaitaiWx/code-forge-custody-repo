package http

import (
	"net/http"
	"testing"
)

// PR + issue handler UT. These cover the day-to-day collaboration flow:
// open an issue, comment, close. The interaction with `is_private` on the
// parent repo matters: anonymous viewers must be able to read issues on a
// public repo (mirrors GH/GL), and conversely must be blocked on private.

// ---------------- ISSUES ----------------

func TestCreateIssue_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "issuebox", "is_private": false,
	}, nil)
	// Anonymous cannot create issues even on a public repo. Read-only =
	// read.
	status, _ := th.req("POST", "/api/repos/alice/issuebox/issues", nil, map[string]any{
		"title": "anon issue", "body": "ha",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon issue create succeeded — auth bypass")
	}
}

func TestCreateIssue_AuthedSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "issuebox", "is_private": false,
	}, nil)

	var out map[string]any
	status := th.reqJSON("POST", "/api/repos/alice/issuebox/issues", sess, map[string]any{
		"title": "first issue", "body": "body text",
	}, &out)
	if status != http.StatusOK && status != http.StatusCreated {
		t.Fatalf("create issue: %d body=%v", status, out)
	}
	if out["title"] != "first issue" {
		t.Errorf("returned title=%v", out["title"])
	}
}

// Issues list on a PUBLIC repo: anon must see it (the Phase-7 boundary).
func TestListIssues_PublicRepoAnonymouslyReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "ossissues", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos/alice/ossissues/issues", sess, map[string]any{
		"title": "seed",
	}, nil)

	status, body := th.req("GET", "/api/repos/alice/ossissues/issues", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("anon list issues on public: want 200, got %d body=%s", status, body)
	}
	if !contains(string(body), "seed") {
		t.Errorf("listing missing 'seed': %s", body)
	}
}

// Issues list on a PRIVATE repo: anon must be denied.
func TestListIssues_PrivateRepoAnonymouslyDenied(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "secret", "is_private": true,
	}, nil)

	status, body := th.req("GET", "/api/repos/alice/secret/issues", nil, nil)
	if status == http.StatusOK {
		t.Fatalf("anon list issues on PRIVATE: got 200 body=%s", body)
	}
	if status >= 500 {
		t.Errorf("anon list on private leaked 5xx: %d", status)
	}
}

// Anon GET of a SPECIFIC issue on a public repo: must succeed. Customers
// share issue links externally; if they 401, the link is broken.
func TestGetIssue_PublicRepoAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "share", "is_private": false,
	}, nil)
	var issue map[string]any
	th.reqJSON("POST", "/api/repos/alice/share/issues", sess, map[string]any{
		"title": "public-link",
	}, &issue)

	num, ok := issue["number"].(float64)
	if !ok {
		t.Fatalf("issue response missing snake_case 'number' field: %v", issue)
	}

	status, body := th.req("GET", "/api/repos/alice/share/issues/"+itoa(int(num)), nil, nil)
	if status != http.StatusOK {
		t.Fatalf("anon GET issue on public: want 200, got %d body=%s", status, body)
	}
}

// Comment on an issue: requires auth, and must succeed for any
// authenticated user (issues are collaboration surface, not gated to
// repo owners — until labels/permissions restrict).
func TestCommentOnIssue_AuthedSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "discuss", "is_private": false,
	}, nil)
	var issue map[string]any
	th.reqJSON("POST", "/api/repos/alice/discuss/issues", aliceSess, map[string]any{
		"title": "open",
	}, &issue)

	num := int(issue["number"].(float64))
	bobSess := th.loginAs("bob", "bobpass12345")
	status, body := th.req("POST",
		"/api/repos/alice/discuss/issues/"+itoa(num)+"/comments",
		bobSess, map[string]any{"body": "from bob"})
	if status != http.StatusOK && status != http.StatusCreated {
		t.Fatalf("bob comment: %d %s", status, body)
	}
}

// ---------------- PRs (PullRequests) ----------------

// Anon CANNOT open a PR even on a public repo — opening writes to the
// store. (Forking + opening from anon is a separate flow not covered here.)
func TestCreatePR_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "pr-repo", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/pr-repo/pulls", nil, map[string]any{
		"title": "anon PR", "head": "main", "base": "main",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon PR create succeeded — auth bypass")
	}
}

// Listing PRs on a public repo should be anon-readable (Phase-7 boundary).
func TestListPRs_PublicAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "public-prs", "is_private": false,
	}, nil)

	status, _ := th.req("GET", "/api/repos/alice/public-prs/pulls", nil, nil)
	if status != http.StatusOK {
		t.Errorf("anon GET /pulls on public: want 200, got %d", status)
	}
}

// Tiny itoa to avoid pulling strconv into the test file's import list.
func itoa(n int) string {
	if n == 0 {
		return "0"
	}
	neg := n < 0
	if neg {
		n = -n
	}
	var buf [20]byte
	i := len(buf)
	for n > 0 {
		i--
		buf[i] = byte('0' + n%10)
		n /= 10
	}
	if neg {
		i--
		buf[i] = '-'
	}
	return string(buf[i:])
}
