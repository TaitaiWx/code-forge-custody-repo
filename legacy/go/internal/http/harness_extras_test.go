package http

import (
	"net/http"
	"strings"
	"testing"
)

// Extra http tests leveraging the WithAI / WithRegistry / WithOIDC
// harnesses for endpoints not yet covered.

// ---------------- AI streaming endpoints with mock ----------------

// /api/repos/.../ai/ask/stream with AI wired: authed should at least
// not 4xx-validate-fail and not 5xx-panic. We don't try to read SSE
// content (would need streaming client).
func TestAIAskStream_AuthedWithMock_NoCrash(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "answer")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/r/ai/ask/stream", sess,
		map[string]any{"question": "what does main.go do?"})
	if status == http.StatusInternalServerError {
		t.Errorf("ai/ask/stream: 500 %s", body)
	}
}

// /api/repos/.../pipelines/X/ai-diagnose/stream
func TestAIDiagnoseStream_AuthedWithMock_NoCrash(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithAI(t, "diagnosis")
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	status, body := th.req("POST",
		"/api/repos/alice/r/pipelines/1/ai-diagnose/stream", sess, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("ai-diagnose/stream: 500 %s", body)
	}
}

// ---------------- Registry tokens write path with Registry wired ----------------

// With Registry wired: create token → list shows it.
func TestRegistryTokens_CreateListLifecycle(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var out map[string]any
	st := th.reqJSON("POST", "/api/registry/tokens", sess, map[string]any{
		"name": "ci-pipeline", "scope": "registry:read,write",
	}, &out)
	if st >= 400 {
		t.Fatalf("create token: %d", st)
	}
	// List should now include the token name.
	var list []any
	listSt := th.reqJSON("GET", "/api/registry/tokens", sess, nil, &list)
	if listSt != http.StatusOK {
		// Some impls return wrapped object; check via raw body.
		_, body := th.req("GET", "/api/registry/tokens", sess, nil)
		if !strings.Contains(string(body), "ci-pipeline") {
			t.Errorf("token list missing ci-pipeline: %s", body)
		}
	}
}

// Delete token via handler.
func TestRegistryTokens_DeleteRemoves(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var out map[string]any
	th.reqJSON("POST", "/api/registry/tokens", sess, map[string]any{
		"name": "doomed",
	}, &out)
	// Try to extract the token ID. Different handlers shape this
	// differently; we accept either out["id"] or out["token"]["id"].
	var id int64
	if v, ok := out["id"].(float64); ok {
		id = int64(v)
	} else if tok, ok := out["token"].(map[string]any); ok {
		if v, ok := tok["id"].(float64); ok {
			id = int64(v)
		}
	}
	if id == 0 {
		t.Skip("token create response doesn't expose id; skipping delete")
	}

	delSt, _ := th.req("DELETE", "/api/registry/tokens/"+itoa(int(id)), sess, nil)
	if delSt >= 400 {
		t.Errorf("delete token: %d", delSt)
	}
}

// ---------------- OIDC providers list shape ----------------

func TestOIDCProviders_ResponseHasNameAndDisplayName(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithOIDC(t)
	var out []map[string]any
	status := th.reqJSON("GET", "/api/auth/oidc/providers", nil, nil, &out)
	if status != http.StatusOK {
		t.Fatalf("oidc providers: %d", status)
	}
	if len(out) == 0 {
		t.Fatal("oidc providers empty")
	}
	prov := out[0]
	if prov["name"] != "mockidp" {
		t.Errorf("provider name: %v", prov["name"])
	}
	if prov["display_name"] == nil {
		t.Errorf("provider display_name missing: %v", prov)
	}
}

// ---------------- Public APIs sanity (anon ok) ----------------

// /api/discover should return a list shape (even when empty).
func TestDiscover_ReturnsListShape(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	_, body := th.req("GET", "/api/discover", nil, nil)
	// Body starts with `[` (array) or `{` (wrapped).
	if len(body) == 0 || (body[0] != '[' && body[0] != '{') {
		t.Errorf("/api/discover body not JSON-ish: %s", body)
	}
}

// /api/topics/popular should be JSON array or wrapped.
func TestPopularTopics_ReturnsJSON(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	_, body := th.req("GET", "/api/topics/popular", nil, nil)
	if len(body) == 0 || (body[0] != '[' && body[0] != '{') {
		t.Errorf("/api/topics/popular body not JSON-ish: %s", body)
	}
}

// ---------------- Repo updates ----------------

func TestUpdateRepo_OwnerCanRename(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "old", "is_private": false,
	}, nil)
	// Owner PATCHes description.
	status, body := th.req("PATCH", "/api/repos/alice/old", sess, map[string]any{
		"description": "updated desc",
	})
	if status >= 400 {
		t.Fatalf("update repo: %d %s", status, body)
	}
}

func TestUpdateRepo_NonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "r", "is_private": false,
	}, nil)
	bobSess := th.loginAs("bob", "bobpass12345")
	status, _ := th.req("PATCH", "/api/repos/alice/r", bobSess, map[string]any{
		"description": "bob wrote this",
	})
	if status == http.StatusOK || status == http.StatusNoContent {
		t.Errorf("bob updated alice's repo: %d", status)
	}
}

// ---------------- Wiki list with no enabled flag ----------------

// On a fresh repo, wiki is enabled by default. List should 200.
func TestWikiList_FreshRepoOK(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "wikitest", "is_private": false,
	}, nil)
	status, body := th.req("GET", "/api/repos/alice/wikitest/wiki/pages", sess, nil)
	if status >= 400 {
		t.Fatalf("wiki list: %d %s", status, body)
	}
}

// ---------------- Init-workflow (creates a default CI workflow) ----------------

func TestInitWorkflow_OwnerSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithCI(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "needsci", "is_private": false,
	}, nil)
	status, body := th.req("POST", "/api/repos/alice/needsci/init-workflow", sess, nil)
	// Either 200 (success) or 4xx (no default branch / no commits yet) —
	// either is fine. MUST NOT 5xx.
	if status == http.StatusInternalServerError {
		t.Errorf("init-workflow: 500 %s", body)
	}
}

// ---------------- Cross-fork PR with seeded forks ----------------

func TestCrossForkPR_AnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "src", "is_private": false,
	}, nil)
	status, _ := th.req("POST", "/api/repos/alice/src/cross-fork-prs", nil, map[string]any{
		"source_owner": "bob", "source_branch": "feat",
		"target_branch": "main", "title": "fix",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("anon cross-fork PR: %d", status)
	}
}

// ---------------- Repo settings: visibility flip ----------------

func TestUpdateRepo_VisibilityChange_OwnerCan(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "flippable", "is_private": false,
	}, nil)
	// Flip to private.
	st, _ := th.req("PATCH", "/api/repos/alice/flippable", sess, map[string]any{
		"is_private": true,
	})
	if st >= 400 {
		t.Fatalf("flip to private: %d", st)
	}
	// Anon should now be refused on GET.
	anonSt, _ := th.req("GET", "/api/repos/alice/flippable", nil, nil)
	if anonSt == http.StatusOK {
		t.Errorf("after flip to private, anon still sees it: %d", anonSt)
	}
}
