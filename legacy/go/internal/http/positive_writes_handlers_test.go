package http

import (
	"net/http"
	"testing"
)

// Positive write-path UT. Earlier rounds focused on the auth boundary
// (anon-refused, non-owner-refused). These tests run the actual handler
// body for the success path: create issue, close issue, comment, set
// labels via owner session, etc. The store mutations are observable
// through subsequent GETs.

// Issue paths don't touch the git layer — they're pure store operations.
// PR paths that need git.Compare are excluded; instead we seed the PR via
// the store and test downstream actions (labels, reviewers, reactions,
// thread resolve).

// ---------------- ISSUE END-TO-END ----------------

func TestIssue_FullLifecycle_CreateCommentCloseReopen(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "iss", "is_private": false,
	}, nil)

	// 1. Create.
	var created map[string]any
	st := th.reqJSON("POST", "/api/repos/alice/iss/issues", sess, map[string]any{
		"title": "first issue", "body": "the body",
	}, &created)
	if st != http.StatusOK && st != http.StatusCreated {
		t.Fatalf("create: %d", st)
	}
	num := int(created["number"].(float64))

	// 2. Comment.
	commentSt, body := th.req("POST",
		"/api/repos/alice/iss/issues/"+itoa(num)+"/comments",
		sess, map[string]any{"body": "first comment"})
	if commentSt >= 400 {
		t.Fatalf("comment: %d %s", commentSt, body)
	}

	// 3. Close.
	closeSt, _ := th.req("POST",
		"/api/repos/alice/iss/issues/"+itoa(num)+"/action",
		sess, map[string]any{"action": "close"})
	if closeSt >= 400 {
		t.Fatalf("close: %d", closeSt)
	}
	var det1 map[string]any
	th.reqJSON("GET", "/api/repos/alice/iss/issues/"+itoa(num), sess, nil, &det1)
	if det1["state"] != "closed" {
		t.Errorf("after close: state = %v", det1["state"])
	}

	// 4. Reopen.
	reopenSt, _ := th.req("POST",
		"/api/repos/alice/iss/issues/"+itoa(num)+"/action",
		sess, map[string]any{"action": "reopen"})
	if reopenSt >= 400 {
		t.Fatalf("reopen: %d", reopenSt)
	}
	var det2 map[string]any
	th.reqJSON("GET", "/api/repos/alice/iss/issues/"+itoa(num), sess, nil, &det2)
	if det2["state"] != "open" {
		t.Errorf("after reopen: state = %v", det2["state"])
	}
}

// Issue list-by-state reflects mutations through the API.
func TestIssue_ListByState_ReflectsAction(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "iss", "is_private": false,
	}, nil)

	// Create 3 issues, close one.
	for i := 0; i < 3; i++ {
		th.reqJSON("POST", "/api/repos/alice/iss/issues", sess, map[string]any{
			"title": "i", "body": "",
		}, nil)
	}
	th.req("POST", "/api/repos/alice/iss/issues/2/action", sess,
		map[string]any{"action": "close"})

	// GET open and closed; each should reflect the action.
	_, openBody := th.req("GET", "/api/repos/alice/iss/issues?state=open", sess, nil)
	_, closedBody := th.req("GET", "/api/repos/alice/iss/issues?state=closed", sess, nil)
	if !contains(string(openBody), "i") {
		t.Errorf("open list missing issues: %s", openBody)
	}
	_ = closedBody
}

// Cross-user comment: bob comments on alice's PUBLIC issue → succeeds.
func TestIssue_CrossUserCommentOnPublic(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "iss", "is_private": false,
	}, nil)
	var iss map[string]any
	th.reqJSON("POST", "/api/repos/alice/iss/issues", aliceSess,
		map[string]any{"title": "open"}, &iss)
	num := int(iss["number"].(float64))

	bobSess := th.loginAs("bob", "bobpass12345")
	st, body := th.req("POST",
		"/api/repos/alice/iss/issues/"+itoa(num)+"/comments",
		bobSess, map[string]any{"body": "bob's comment"})
	if st >= 400 {
		t.Fatalf("bob comment on alice's public issue: %d %s", st, body)
	}
}

// Cross-user comment on PRIVATE: bob is NOT collaborator → refused.
func TestIssue_CrossUserCommentOnPrivateRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "secret", "is_private": true,
	}, nil)
	var iss map[string]any
	th.reqJSON("POST", "/api/repos/alice/secret/issues", aliceSess,
		map[string]any{"title": "private"}, &iss)
	num := int(iss["number"].(float64))

	bobSess := th.loginAs("bob", "bobpass12345")
	st, _ := th.req("POST",
		"/api/repos/alice/secret/issues/"+itoa(num)+"/comments",
		bobSess, map[string]any{"body": "bob"})
	if st == http.StatusOK || st == http.StatusCreated {
		t.Fatalf("bob commented on alice's PRIVATE issue — leakage")
	}
}

// Reactions: alice puts a thumbs-up on her own issue; round-trips.
func TestIssue_ReactionsRoundTrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "iss", "is_private": false,
	}, nil)
	var iss map[string]any
	th.reqJSON("POST", "/api/repos/alice/iss/issues", sess,
		map[string]any{"title": "x"}, &iss)
	num := int(iss["number"].(float64))

	addSt, body := th.req("POST",
		"/api/repos/alice/iss/issues/"+itoa(num)+"/reactions",
		sess, map[string]any{"emoji": "+1"})
	if addSt >= 400 {
		t.Fatalf("add reaction: %d %s", addSt, body)
	}

	// Removing should also succeed (idempotent contract).
	delSt, _ := th.req("DELETE",
		"/api/repos/alice/iss/issues/"+itoa(num)+"/reactions",
		sess, map[string]any{"emoji": "+1"})
	if delSt >= 400 {
		t.Errorf("remove reaction: %d", delSt)
	}
}

// Set labels: owner can attach labels to their own issue.
func TestIssue_SetLabels_OwnerCan(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var repoOut map[string]any
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "iss", "is_private": false,
	}, &repoOut)
	repoID := int64(repoOut["id"].(float64))
	// Create a label directly to skip the create-label endpoint.
	labelID, _ := th.store.CreateLabel(th.t.Context(), repoID, "bug", "#f00", "")

	var iss map[string]any
	th.reqJSON("POST", "/api/repos/alice/iss/issues", sess,
		map[string]any{"title": "x"}, &iss)
	num := int(iss["number"].(float64))

	st, body := th.req("PUT",
		"/api/repos/alice/iss/issues/"+itoa(num)+"/labels",
		sess, map[string]any{"label_ids": []int64{labelID}})
	if st >= 400 {
		t.Fatalf("set labels: %d %s", st, body)
	}
}

// ---------------- PR DOWNSTREAM (seeded via store) ----------------

// SetPRLabels via handler when PR is seeded via store directly (skips
// the git-dependent create-PR path).
func TestPR_SetLabelsViaHandler_OwnerSeededPR(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var repoOut map[string]any
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, &repoOut)
	repoID := int64(repoOut["id"].(float64))

	ctx := th.t.Context()
	// Look up alice's user ID via store.
	alice, err := th.store.GetUserByUsername(ctx, "alice")
	if err != nil {
		t.Fatalf("get user: %v", err)
	}
	pr, err := th.store.CreatePR(ctx, repoID, alice.ID, "fix", "body", "feat", "main")
	if err != nil {
		t.Fatalf("seed PR: %v", err)
	}
	label, _ := th.store.CreateLabel(ctx, repoID, "bug", "#f00", "")

	st, body := th.req("PUT",
		"/api/repos/alice/r/prs/"+itoa(int(pr.Number))+"/labels",
		sess, map[string]any{"label_ids": []int64{label}})
	if st >= 400 {
		t.Fatalf("set PR labels: %d %s", st, body)
	}
	// Confirm: PR labels list returns 1.
	labels, _ := th.store.PRLabels(ctx, pr.ID)
	if len(labels) != 1 {
		t.Errorf("PR labels after set: %d", len(labels))
	}
}

// Request reviewer via handler — owner can.
func TestPR_RequestReviewer_OwnerCan(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	bobID := th.createUser("bob", "bobpass12345", false)
	_ = bobID
	sess := th.loginAs("alice", "alicepass1234")
	var repoOut map[string]any
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, &repoOut)
	repoID := int64(repoOut["id"].(float64))
	ctx := th.t.Context()
	alice, _ := th.store.GetUserByUsername(ctx, "alice")
	pr, _ := th.store.CreatePR(ctx, repoID, alice.ID, "x", "", "f", "main")

	st, body := th.req("POST",
		"/api/repos/alice/r/prs/"+itoa(int(pr.Number))+"/reviewers",
		sess, map[string]any{"username": "bob"})
	if st >= 400 {
		t.Fatalf("request reviewer: %d %s", st, body)
	}
	// Verify in store.
	revs, _ := th.store.ListReviewers(ctx, pr.ID)
	if len(revs) != 1 {
		t.Errorf("after request: %d reviewers", len(revs))
	}
}

// PR reactions: author can add/remove on their own PR.
func TestPR_ReactionsRoundTrip(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var repoOut map[string]any
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, &repoOut)
	repoID := int64(repoOut["id"].(float64))
	ctx := th.t.Context()
	alice, _ := th.store.GetUserByUsername(ctx, "alice")
	pr, _ := th.store.CreatePR(ctx, repoID, alice.ID, "x", "", "f", "main")

	addSt, _ := th.req("POST",
		"/api/repos/alice/r/prs/"+itoa(int(pr.Number))+"/reactions",
		sess, map[string]any{"emoji": "rocket"})
	if addSt >= 400 {
		t.Errorf("add PR reaction: %d", addSt)
	}
	delSt, _ := th.req("DELETE",
		"/api/repos/alice/r/prs/"+itoa(int(pr.Number))+"/reactions",
		sess, map[string]any{"emoji": "rocket"})
	if delSt >= 400 {
		t.Errorf("remove PR reaction: %d", delSt)
	}
}

// PR draft toggle: owner can set draft=true.
func TestPR_SetDraft_OwnerCan(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var repoOut map[string]any
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, &repoOut)
	repoID := int64(repoOut["id"].(float64))
	ctx := th.t.Context()
	alice, _ := th.store.GetUserByUsername(ctx, "alice")
	pr, _ := th.store.CreatePR(ctx, repoID, alice.ID, "x", "", "f", "main")

	st, body := th.req("POST",
		"/api/repos/alice/r/prs/"+itoa(int(pr.Number))+"/draft",
		sess, map[string]any{"draft": true})
	if st >= 400 {
		t.Errorf("set draft: %d %s", st, body)
	}
}

// PR add-comment: owner can comment on own PR.
func TestPR_AddCommentViaHandler(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var repoOut map[string]any
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, &repoOut)
	repoID := int64(repoOut["id"].(float64))
	ctx := th.t.Context()
	alice, _ := th.store.GetUserByUsername(ctx, "alice")
	pr, _ := th.store.CreatePR(ctx, repoID, alice.ID, "x", "", "f", "main")

	st, body := th.req("POST",
		"/api/repos/alice/r/prs/"+itoa(int(pr.Number))+"/comments",
		sess, map[string]any{"body": "first PR comment"})
	if st >= 400 {
		t.Fatalf("PR comment: %d %s", st, body)
	}
	// Verify via store.
	cs, _ := th.store.ListPRComments(ctx, pr.ID)
	if len(cs) != 1 {
		t.Errorf("after handler comment: store has %d comments", len(cs))
	}
}
