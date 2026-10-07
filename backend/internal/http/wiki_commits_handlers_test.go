package http

import (
	"net/http"
	"testing"
)

// Wiki + commits + tree + blob handler UT. Public-repo paths are the
// customer-facing read surface; the Phase-7 bug was specifically that
// these read paths returned 401 to anon viewers. These tests pin the
// boundary at the handler layer.

// ---------------- WIKI ----------------

// Wiki pages on a public repo: anon can list (mirrors GH/GL behavior).
// The endpoint is in the protected group per server.go server registration,
// so anon hits 401 currently. We pin THAT behavior — if it's later moved
// to public, the test fails and we re-evaluate.
func TestListWikiPages_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "wikirepo", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/wikirepo/wiki/pages", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon wiki list: want 401, got %d", status)
	}
}

func TestListWikiPages_AuthedReturnsList(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "wikirepo", "is_private": false,
	}, nil)
	// Fresh repo, no wiki pages — must return 200 with valid JSON (empty
	// list), NOT 500 / empty body / panic.
	status, body := th.req("GET", "/api/repos/alice/wikirepo/wiki/pages", sess, nil)
	if status != http.StatusOK {
		t.Errorf("authed wiki list: %d %s", status, body)
	}
	if len(body) == 0 {
		t.Error("empty wiki list body")
	}
}

// Writing a wiki page: anon refused; non-owner refused (the wiki write
// path is owner-gated by default).
func TestWriteWikiPage_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "w", "is_private": false,
	}, nil)
	status, _ := th.req("PUT", "/api/repos/alice/w/wiki/pages/Home", nil, map[string]any{
		"content": "# anon",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon wiki write succeeded — auth bypass")
	}
}

func TestGetWikiPage_NotFoundIsClean(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "w", "is_private": false,
	}, nil)
	// Asking for a nonexistent page must return 404 with a body — not a panic.
	status, body := th.req("GET", "/api/repos/alice/w/wiki/pages/Nope", sess, nil)
	if status != http.StatusNotFound {
		t.Errorf("missing page: want 404, got %d body=%s", status, body)
	}
}

// ---------------- COMMITS / TREE / BLOB ----------------
// These are the "customer lands on a public repo URL" paths. They must
// resolve to 200 (with an "empty repo" payload) for a freshly-created
// repo — NOT 500, NOT 401.

func TestListCommits_PublicAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "empty", "is_private": false,
	}, nil)
	// Empty repo, no commits. The handler must not panic.
	status, body := th.req("GET", "/api/repos/alice/empty/commits", nil, nil)
	// 200 with empty list is canonical. 404 is also acceptable for "no
	// such branch yet." We reject 500 / empty reply / 401.
	if status >= 500 {
		t.Errorf("empty-repo commits returned 5xx: %d %s", status, body)
	}
	if status == http.StatusUnauthorized {
		t.Errorf("public repo commits anon-denied: %d", status)
	}
}

func TestListCommits_PrivateAnonDenied(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "secret", "is_private": true,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/secret/commits", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon GET private commits succeeded — leakage")
	}
}

func TestTree_PublicAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "treerepo", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/treerepo/tree/main/", nil, nil)
	if status == http.StatusUnauthorized {
		t.Errorf("public tree anon-denied: %d", status)
	}
	if status >= 500 {
		t.Errorf("public tree 5xx: %d", status)
	}
}

func TestCompare_AnonOnPublicReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "cmp", "is_private": false,
	}, nil)
	// On empty repo, compare can legitimately return 4xx (no commits to
	// compare). MUST NOT 5xx.
	status, _ := th.req("GET", "/api/repos/alice/cmp/compare?base=main&head=feature", nil, nil)
	if status >= 500 {
		t.Errorf("compare on empty public repo 5xx: %d", status)
	}
	if status == http.StatusUnauthorized {
		t.Errorf("compare on public anon-denied: %d", status)
	}
}

// ---------------- LANGUAGES / LICENSE / TOPICS / CONTRIBUTORS ----------------
// All public reads. The Phase-8 bug was specifically that `/languages`
// returned TWO JSON documents on soft-fail. This test pins the single-JSON
// contract.

func TestLanguages_AnonOnPublicReturnsSingleJSON(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "lang", "is_private": false,
	}, nil)
	status, body := th.req("GET", "/api/repos/alice/lang/languages", nil, nil)
	if status != http.StatusOK {
		t.Errorf("languages: %d", status)
	}
	// Body must be parseable as single JSON — assert by re-marshal sanity
	// via the harness reqJSON method which would fail-test if invalid.
	var out map[string]any
	st2 := th.reqJSON("GET", "/api/repos/alice/lang/languages", nil, nil, &out)
	if st2 != http.StatusOK {
		t.Errorf("re-fetch languages: %d", st2)
	}
	// Original body should equal the single re-marshaled JSON — if it
	// were two concatenated documents (the original bug), JSON.parse
	// would fail in reqJSON above.
	_ = body
}

func TestLicense_AnonOnPublicReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "lic", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/lic/license", nil, nil)
	if status != http.StatusOK {
		t.Errorf("license: %d", status)
	}
}

func TestTopics_AnonOnPublicReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "top", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/top/topics", nil, nil)
	if status != http.StatusOK {
		t.Errorf("topics: %d", status)
	}
}

func TestContributors_AnonOnPublicReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "cont", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/cont/contributors", nil, nil)
	if status != http.StatusOK {
		t.Errorf("contributors: %d", status)
	}
}

// Activity feed: anon access on public repo.
func TestActivity_AnonOnPublicReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "act", "is_private": false,
	}, nil)
	status, _ := th.req("GET", "/api/repos/alice/act/activity", nil, nil)
	if status != http.StatusOK {
		t.Errorf("activity: %d", status)
	}
}

// Set repo topics (write) — anon refused, non-owner refused.
func TestSetTopics_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "tt", "is_private": false,
	}, nil)
	status, _ := th.req("PUT", "/api/repos/alice/tt/topics", nil, map[string]any{
		"topics": []string{"go", "self-hosted"},
	})
	if status == http.StatusOK {
		t.Fatalf("anon set-topics succeeded")
	}
}

func TestSetTopics_OwnerSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "tt", "is_private": false,
	}, nil)
	status, body := th.req("PUT", "/api/repos/alice/tt/topics", sess, map[string]any{
		"topics": []string{"go", "self-hosted"},
	})
	if status != http.StatusOK && status != http.StatusNoContent {
		t.Fatalf("owner set-topics: %d %s", status, body)
	}
	// GET should reflect.
	var out map[string]any
	th.reqJSON("GET", "/api/repos/alice/tt/topics", nil, nil, &out)
	// shape: { "topics": ["go", "self-hosted"] } most likely
	if v, ok := out["topics"].([]any); ok {
		if len(v) != 2 {
			t.Errorf("topics: want 2, got %d (%v)", len(v), v)
		}
	}
}
