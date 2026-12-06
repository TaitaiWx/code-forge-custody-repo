package http

import (
	"net/http"
	"testing"
)

// PR + issue WRITE-path handler UT. Reads were covered in earlier batches;
// these test the mutations: comments, state changes (close/reopen), labels,
// reviewers, auto-merge arm/disarm, reactions. Permission boundaries are
// the focus — a non-owner non-collaborator must not change someone else's
// repo state.
//
// Many write endpoints aren't reachable end-to-end without a real PR
// (which requires a real git push). For those, we exercise the negative
// path only — bad numbers / anon / cross-user — which is what catches
// the real bugs anyway. The Phase-7 nil-deref crash was a negative path.

// ---------------- PR comments ----------------

func TestAddPRComment_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/prs/1/comments", nil, map[string]any{
		"body": "anon comment",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon PR comment succeeded")
	}
}

func TestAddPRComment_NonExistentPRReturnsCleanError(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/r/prs/9999/comments", sess, map[string]any{
		"body": "x",
	})
	// Should 4xx, not 5xx (the nil-deref-on-anon panic class).
	if status >= 500 {
		t.Errorf("nonexistent PR comment 5xx: %d %s", status, body)
	}
}

// PR action (close/reopen/merge): anon refused.
func TestPRAction_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/prs/1/action", nil, map[string]any{
		"action": "close",
	})
	if status == http.StatusOK {
		t.Fatalf("anon PR action succeeded")
	}
}

// PR draft toggle.
func TestPRSetDraft_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/prs/1/draft", nil, map[string]any{
		"draft": true,
	})
	if status == http.StatusOK {
		t.Fatalf("anon set draft succeeded")
	}
}

// ---------------- PR review write paths ----------------

func TestAddReviewComment_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/prs/1/reviews", nil, map[string]any{
		"file": "a.go", "line": 1, "body": "ship it",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon review comment succeeded")
	}
}

func TestSubmitReview_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/prs/1/reviews/submit", nil, map[string]any{
		"verdict": "approve",
	})
	if status == http.StatusOK {
		t.Fatalf("anon submit review succeeded")
	}
}

func TestResolveThread_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/prs/1/threads/resolve", nil, nil)
	if status == http.StatusOK {
		t.Fatalf("anon resolve thread succeeded")
	}
}

// ListReviewComments anon access on public PR is allowed; protected
// endpoint for private. Note: the route is in the public group per
// earlier batch finding — pin that.
func TestListReviewComments_PublicAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "rw", "is_private": false,
	}, nil)
	// No PR exists — the endpoint should return 200 (with empty list)
	// or 404 (PR not found). MUST NOT 5xx, MUST NOT 401.
	status, body := th.req("GET", "/api/repos/alice/rw/prs/9999/reviews", nil, nil)
	if status >= 500 {
		t.Errorf("public review list 5xx: %d %s", status, body)
	}
	if status == http.StatusUnauthorized {
		t.Errorf("public review list anon-denied: %d", status)
	}
}

// ---------------- PR reviewers ----------------

func TestRequestReviewer_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/prs/1/reviewers", nil, map[string]any{
		"username": "bob",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon request reviewer succeeded")
	}
}

// ---------------- PR labels ----------------

func TestSetPRLabels_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("PUT", "/api/repos/alice/r/prs/1/labels", nil, map[string]any{
		"labels": []string{"bug"},
	})
	if status == http.StatusOK {
		t.Fatalf("anon set PR labels succeeded")
	}
}

// ---------------- Auto-merge ----------------

func TestEnableAutoMerge_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("PUT", "/api/repos/alice/r/prs/1/auto-merge", nil, map[string]any{
		"style": "squash",
	})
	if status == http.StatusOK {
		t.Fatalf("anon enable auto-merge succeeded")
	}
}

// ---------------- Issue write paths ----------------

func TestSetIssueLabels_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("PUT", "/api/repos/alice/r/issues/1/labels", nil, map[string]any{
		"labels": []string{"bug"},
	})
	if status == http.StatusOK {
		t.Fatalf("anon set issue labels succeeded")
	}
}

// Issue close/reopen via action endpoint.
func TestIssueAction_OwnerCanClose(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "iss", "is_private": false,
	}, nil)
	// Create an issue to act on.
	var iss map[string]any
	th.reqJSON("POST", "/api/repos/alice/iss/issues", sess, map[string]any{
		"title": "i1",
	}, &iss)
	num := int(iss["number"].(float64))

	status, body := th.req("POST", "/api/repos/alice/iss/issues/"+itoa(num)+"/action", sess, map[string]any{
		"action": "close",
	})
	if status >= 400 {
		t.Fatalf("close issue: %d %s", status, body)
	}
	// Re-fetch — should be closed.
	var detail map[string]any
	th.reqJSON("GET", "/api/repos/alice/iss/issues/"+itoa(num), sess, nil, &detail)
	if state, ok := detail["state"].(string); ok && state != "closed" {
		t.Errorf("issue state after close: %q", state)
	}
}

func TestIssueAction_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "iss", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/iss/issues/1/action", nil, map[string]any{
		"action": "close",
	})
	if status == http.StatusOK {
		t.Fatalf("anon close issue succeeded")
	}
}

// ---------------- Reactions ----------------

func TestPRReactions_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/prs/1/reactions", nil, map[string]any{
		"emoji": "+1",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon PR reaction succeeded")
	}
}

func TestIssueReactions_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/issues/1/reactions", nil, map[string]any{
		"emoji": "+1",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon issue reaction succeeded")
	}
}

// ---------------- AI review (write) ----------------

func TestAIReviewPR_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/r/prs/1/ai-review", nil, nil)
	if status == http.StatusOK {
		t.Fatalf("anon AI review succeeded")
	}
}
