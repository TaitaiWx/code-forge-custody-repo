package http

import (
	"net/http"
	"testing"
)

// Repo handler UT. The public/private boundary is the single most
// security-sensitive line in the codebase — get it wrong and either:
//   a) public repos 401 anonymous viewers (the Phase-7 bug that drove
//      customer bounce), or
//   b) private repos leak content to anonymous viewers (worse — a security
//      incident).
// These tests pin the boundary at the handler layer.

func TestCreateRepo_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("POST", "/api/repos", nil, map[string]any{
		"name": "r1", "is_private": false,
	})
	// Either 401 (auth missing) or 403 (CSRF missing) — both mean "we
	// didn't let an anon caller create a repo." 2xx would be a real bug.
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon POST /api/repos succeeded — auth bypassed")
	}
	if status != http.StatusUnauthorized && status != http.StatusForbidden {
		t.Errorf("anon POST: want 401 or 403, got %d", status)
	}
}

func TestCreateRepo_AuthenticatedSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	var out map[string]any
	status := th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "myrepo", "is_private": false,
	}, &out)
	if status != http.StatusOK && status != http.StatusCreated {
		t.Fatalf("create repo: want 2xx, got %d body=%v", status, out)
	}
	if out["name"] != "myrepo" {
		t.Errorf("returned name=%v, want myrepo", out["name"])
	}
	// Wire format: snake_case keys only.
	if _, hasUC := out["IsPrivate"]; hasUC {
		t.Errorf("response leaks PascalCase key 'IsPrivate'")
	}
}

func TestCreateRepo_DuplicateNameRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	// First create.
	if s, _ := th.req("POST", "/api/repos", sess, map[string]any{
		"name": "dup", "is_private": false,
	}); s >= 400 {
		t.Fatalf("first create failed: %d", s)
	}
	// Second create with same name should fail.
	s, body := th.req("POST", "/api/repos", sess, map[string]any{
		"name": "dup", "is_private": false,
	})
	if s < 400 {
		t.Fatalf("duplicate-name create returned %d, want 4xx; body=%s", s, body)
	}
}

func TestGetRepo_PublicIsAnonymouslyReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "oss", "is_private": false,
	}, nil)

	// Anonymous GET MUST succeed — this is the Phase-7 customer-blocking
	// bug's regression cover.
	status, body := th.req("GET", "/api/repos/alice/oss", nil, nil)
	if status != http.StatusOK {
		t.Fatalf("anon GET public repo: want 200, got %d body=%s", status, body)
	}
}

func TestGetRepo_PrivateAnonymouslyDenied(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "secret", "is_private": true,
	}, nil)

	status, body := th.req("GET", "/api/repos/alice/secret", nil, nil)
	if status == http.StatusOK {
		t.Fatalf("anon GET private repo leaked data: 200 body=%s", body)
	}
	if status != http.StatusUnauthorized && status != http.StatusNotFound {
		t.Errorf("anon GET private: want 401 or 404, got %d", status)
	}
}

// Cross-user access: bob should not see alice's private repo.
func TestGetRepo_PrivateBlocksOtherUsers(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)

	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "secret", "is_private": true,
	}, nil)

	bobSess := th.loginAs("bob", "bobpass12345")
	status, body := th.req("GET", "/api/repos/alice/secret", bobSess, nil)
	if status == http.StatusOK {
		t.Fatalf("bob saw alice's private repo: 200 body=%s", body)
	}
	if status >= 500 {
		t.Errorf("bob GET alice/secret returned 5xx: %d", status)
	}
}

// Admin override: admin should see EVERY repo (otherwise admin tooling
// breaks). The default seed admin role is_admin=true.
func TestGetRepo_AdminCanReadAnyPrivateRepo(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("rootadm", "adminpass123", true)

	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "secret", "is_private": true,
	}, nil)

	adminSess := th.loginAs("rootadm", "adminpass123")
	status, body := th.req("GET", "/api/repos/alice/secret", adminSess, nil)
	if status != http.StatusOK {
		t.Errorf("admin GET private: want 200, got %d body=%s", status, body)
	}
}

func TestDeleteRepo_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "doomed", "is_private": false,
	}, nil)
	// Anonymous DELETE must NOT succeed even on a public repo. Reading is
	// public; writing is not.
	status, _ := th.req("DELETE", "/api/repos/alice/doomed", nil, nil)
	if status == http.StatusOK || status == http.StatusNoContent {
		t.Fatalf("anon DELETE succeeded — auth bypass")
	}
}

func TestDeleteRepo_NonOwnerNonAdminRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "mine", "is_private": false,
	}, nil)

	bobSess := th.loginAs("bob", "bobpass12345")
	status, body := th.req("DELETE", "/api/repos/alice/mine", bobSess, nil)
	if status == http.StatusOK || status == http.StatusNoContent {
		t.Fatalf("bob deleted alice's repo: %d body=%s", status, body)
	}
}

// repo metadata JSON wire-format pinning. Specific keys MUST be present
// and snake_case. A regression here breaks every client.
func TestGetRepo_WireKeysAreStable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "stable", "is_private": false,
	}, nil)

	var out map[string]any
	status := th.reqJSON("GET", "/api/repos/alice/stable", nil, nil, &out)
	if status != 200 {
		t.Fatalf("get: %d", status)
	}
	mustHave := []string{"id", "name", "is_private"}
	for _, k := range mustHave {
		if _, ok := out[k]; !ok {
			t.Errorf("missing key %q in repo JSON: %v", k, out)
		}
	}
	// And no uppercase keys.
	for k := range out {
		for _, c := range k {
			if c >= 'A' && c <= 'Z' {
				t.Errorf("uppercase key %q in repo JSON", k)
				break
			}
		}
	}
}

// /api/repos (the listing endpoint) is in the RequireUser group. Verify
// anon hits 401 — and that listing as a logged-in user includes their own.
func TestListRepos_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	status, _ := th.req("GET", "/api/repos", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon GET /api/repos: want 401, got %d", status)
	}
}

func TestListRepos_AuthedSeesOwn(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r1", "is_private": false,
	}, nil)
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "r2", "is_private": true,
	}, nil)

	status, body := th.req("GET", "/api/repos", sess, nil)
	if status != http.StatusOK {
		t.Fatalf("list: %d %s", status, body)
	}
	if !contains(string(body), "r1") || !contains(string(body), "r2") {
		t.Errorf("listing missing r1 or r2: %s", body)
	}
}

func contains(haystack, needle string) bool {
	return len(haystack) >= len(needle) && indexOf(haystack, needle) >= 0
}

func indexOf(s, sub string) int {
	for i := 0; i+len(sub) <= len(s); i++ {
		if s[i:i+len(sub)] == sub {
			return i
		}
	}
	return -1
}
