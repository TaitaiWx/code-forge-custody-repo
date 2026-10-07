package http

import (
	"net/http"
	"testing"
)

// Webhook handler UT. Webhooks fire on push / PR / issue events to external
// systems. Misrouted permissions here = an attacker can register a webhook
// on someone else's repo and exfiltrate every push event.

func TestListWebhooks_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "wh", "is_private": false,
	}, nil)

	// Webhooks list is in the protected group — anon must hit 401.
	status, _ := th.req("GET", "/api/repos/alice/wh/webhooks", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon GET webhooks: want 401, got %d", status)
	}
}

func TestCreateWebhook_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "wh", "is_private": false,
	}, nil)

	status, _ := th.req("POST", "/api/repos/alice/wh/webhooks", nil, map[string]any{
		"url": "https://evil.example.com/exfil",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon webhook create succeeded — security regression")
	}
}

// Non-owner non-admin cannot create a webhook on someone else's repo. If
// they could, they'd see every push on that repo via the hook callback.
func TestCreateWebhook_NonOwnerRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	th.createUser("bob", "bobpass12345", false)
	aliceSess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", aliceSess, map[string]any{
		"name": "alicewh", "is_private": false,
	}, nil)

	bobSess := th.loginAs("bob", "bobpass12345")
	status, body := th.req("POST", "/api/repos/alice/alicewh/webhooks", bobSess,
		map[string]any{"url": "https://evil/x"})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("bob registered hook on alice's repo: %d %s", status, body)
	}
}

// Owner creates a webhook — happy path. Confirms the handler doesn't
// reject the legitimate case.
func TestCreateWebhook_OwnerSucceeds(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "wh", "is_private": false,
	}, nil)

	status, body := th.req("POST", "/api/repos/alice/wh/webhooks", sess, map[string]any{
		"url": "https://hooks.example.com/forge",
	})
	if status != http.StatusOK && status != http.StatusCreated {
		t.Fatalf("owner webhook create: %d %s", status, body)
	}
}

// ---------------- RELEASES + TAGS ----------------

// Releases on a public repo are anon-readable: customers share release
// URLs externally. A regression here breaks every download link.
func TestListReleases_PublicAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "rel", "is_private": false,
	}, nil)

	status, _ := th.req("GET", "/api/repos/alice/rel/releases", nil, nil)
	if status != http.StatusOK {
		t.Errorf("anon GET public releases: want 200, got %d", status)
	}
}

// Listing tags on a public repo: anon-readable for the same reason.
func TestListTags_PublicAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "tagged", "is_private": false,
	}, nil)

	status, _ := th.req("GET", "/api/repos/alice/tagged/tags", nil, nil)
	if status != http.StatusOK {
		t.Errorf("anon GET tags: want 200, got %d", status)
	}
}

// Creating a release: anon must be refused. Write paths are always gated.
func TestCreateRelease_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "rel", "is_private": false,
	}, nil)

	status, _ := th.req("POST", "/api/repos/alice/rel/releases", nil, map[string]any{
		"tag_name": "v1.0",
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Fatalf("anon release create succeeded")
	}
}

// Branches list on public repo: anon-readable.
func TestListBranches_PublicAnonReadable(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "br", "is_private": false,
	}, nil)

	status, _ := th.req("GET", "/api/repos/alice/br/branches", nil, nil)
	if status != http.StatusOK {
		t.Errorf("anon GET branches: want 200, got %d", status)
	}
}

func TestListBranches_PrivateAnonDenied(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "secret", "is_private": true,
	}, nil)

	status, _ := th.req("GET", "/api/repos/alice/secret/branches", nil, nil)
	if status == http.StatusOK {
		t.Errorf("anon GET private branches succeeded — leakage")
	}
}

// Collaborators list — protected, requires auth. Tests that the endpoint
// is correctly inside the RequireUser group.
func TestListCollaborators_AnonymousRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarness(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	th.reqJSON("POST", "/api/repos", sess, map[string]any{
		"name": "team", "is_private": false,
	}, nil)

	status, _ := th.req("GET", "/api/repos/alice/team/collaborators", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon collaborators: want 401, got %d", status)
	}
}
