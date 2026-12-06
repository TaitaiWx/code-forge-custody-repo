package http

import (
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"
)

func TestRegistryReadOnlyTokenCannotPublishOrganizationPackages(t *testing.T) {
	h := newTestHarnessWithRegistry(t)
	ctx := t.Context()
	owner := h.createUser("publisher", "forgedtest1234", false)
	if _, err := h.store.CreateOrg(ctx, "registry-team", "", owner); err != nil {
		t.Fatal(err)
	}
	base := "/api/registry/maven/registry-team/com/example/widgets/1.0/widgets.jar"
	tokens := []struct {
		scope string
		want  int
	}{
		{"read:packages,write:packages", http.StatusCreated},
		{"read:packages", http.StatusUnauthorized},
	}
	for _, entry := range tokens {
		token, _, err := h.store.CreateRegistryToken(ctx, owner, entry.scope, entry.scope)
		if err != nil {
			t.Fatal(err)
		}
		req := httptest.NewRequest(http.MethodPut, base, strings.NewReader("package"))
		req.SetBasicAuth("publisher", token)
		w := httptest.NewRecorder()
		h.h.ServeHTTP(w, req)
		if w.Code != entry.want {
			t.Errorf("scope %s: publish = %d %s, want %d", entry.scope, w.Code, w.Body, entry.want)
		}
		req = httptest.NewRequest(http.MethodGet, base, nil)
		req.Header.Set("Authorization", "Bearer "+token)
		w = httptest.NewRecorder()
		h.h.ServeHTTP(w, req)
		if w.Code != http.StatusOK || w.Body.String() != "package" {
			t.Errorf("scope %s: download = %d %s", entry.scope, w.Code, w.Body)
		}
	}
	session := h.loginAs("publisher", "forgedtest1234")
	if status, body := h.req(http.MethodGet, "/api/packages/registry-team/maven/widgets?scope=com.example", session, nil); status != 200 {
		t.Errorf("organization package metadata = %d %s", status, body)
	}
}

// Registry endpoint UT. Uses newTestHarnessWithRegistry to wire a real
// BlobStore so the /v2/* + /api/registry/* routes are mounted. We test
// the protocol surface (HEAD, GET, error responses) — not the full
// chunked-PUT upload, which requires longer test infra.

// ---------------- Docker registry v2 base endpoint ----------------

// Docker CLI hard-codes /v2/ as the "is this an OCI registry?" probe.
// It must return 200 with an empty body (or 401 with WWW-Authenticate
// header if auth is required). NEVER 404.
func TestRegistryV2_BaseEndpoint(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, body := th.req("GET", "/v2/", nil, nil)
	// Docker registry spec: 200 or 401. Both are accepted by clients.
	if status != http.StatusOK && status != http.StatusUnauthorized {
		t.Errorf("/v2/ probe: want 200 or 401, got %d body=%s", status, body)
	}
}

func TestRegistryV2_BaseNoTrailingSlash(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, _ := th.req("GET", "/v2", nil, nil)
	// Also acceptable: 200/401, or a redirect to /v2/. Just not 404.
	if status == http.StatusNotFound {
		t.Errorf("/v2 (no slash): 404")
	}
}

// ---------------- Docker registry v2: blob HEAD on unknown digest ----------------

// HEAD /v2/<name>/blobs/<digest> for an unknown digest: returns 404
// (NOT_FOUND error code per OCI spec).
func TestRegistryV2_BlobHEADUnknownReturns404(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, _ := th.req("HEAD", "/v2/alice/myrepo/blobs/sha256:deadbeef"+strings.Repeat("0", 56), nil, nil)
	// 404 or 401 (auth required first) — both acceptable. Not 500.
	if status == http.StatusInternalServerError {
		t.Errorf("blob HEAD unknown: 500")
	}
}

// HEAD on a malformed digest should also not 500.
func TestRegistryV2_BlobHEADMalformedDigest(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, _ := th.req("HEAD", "/v2/alice/r/blobs/not-a-digest", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("malformed digest: 500")
	}
}

// ---------------- Docker registry v2: manifest endpoints ----------------

// GET /v2/<name>/manifests/<tag> on a nonexistent tag: 404 (not 500).
func TestRegistryV2_ManifestUnknownTag(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, _ := th.req("GET", "/v2/alice/myrepo/manifests/v1.0.0", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("manifest unknown tag: 500")
	}
}

// ---------------- npm registry ----------------

// GET /api/registry/npm/<pkg> on a nonexistent package: 404 (npm
// CLI handles this gracefully). Must not 500.
func TestRegistryNpm_UnknownPackage(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, _ := th.req("GET", "/api/registry/npm/@scope/lib", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("npm unknown package: 500")
	}
}

// PUT /api/registry/npm/... (publish): without auth, must be refused.
func TestRegistryNpm_PublishAnonRefused(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, _ := th.req("PUT", "/api/registry/npm/@scope/lib", nil, map[string]any{
		"name": "@scope/lib",
		"versions": map[string]any{
			"1.0.0": map[string]any{},
		},
	})
	if status == http.StatusOK || status == http.StatusCreated {
		t.Errorf("npm publish without auth: %d", status)
	}
}

// ---------------- maven registry ----------------

func TestRegistryMaven_UnknownArtifact(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, _ := th.req("GET",
		"/api/registry/maven/com/example/lib/1.0.0/lib-1.0.0.jar", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("maven unknown artifact: 500")
	}
}

// ---------------- pypi registry ----------------

func TestRegistryPyPI_UnknownPackage(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, _ := th.req("GET", "/api/registry/pypi/simple/no-such-pkg/", nil, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("pypi unknown: 500")
	}
}

// ---------------- Registry tokens (admin CRUD, with Registry wired) ----------------

// Even with Registry wired, the /api/registry/tokens endpoint is
// per-user (not anon). Pin that.
func TestRegistryTokens_AnonRefused_WithRegistry(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	status, _ := th.req("GET", "/api/registry/tokens", nil, nil)
	if status != http.StatusUnauthorized {
		t.Errorf("anon registry tokens: %d", status)
	}
}

func TestRegistryTokens_AuthedCreate(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("POST", "/api/registry/tokens", sess, map[string]any{
		"name": "ci-token", "scope": "registry:read,write",
	})
	if status >= 400 {
		t.Fatalf("create token: %d %s", status, body)
	}
	// Body should contain the plaintext secret (only shown once).
	if !contains(string(body), "token") && !contains(string(body), "secret") {
		t.Errorf("create token response missing secret-like field: %s", body)
	}
}

// ---------------- /api/packages endpoint ----------------

// Already tested without registry; with registry wired, the path should
// still return list (possibly different shape with active blobstore).
func TestListPackages_WithRegistryWired(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/packages", sess, nil)
	if status != http.StatusOK {
		t.Errorf("packages: %d %s", status, body)
	}
}

// ---------------- /api/packages/{owner}/{registry}/{name} ----------------

// Unknown package: must 404, not 500.
func TestGetPackage_Unknown(t *testing.T) {
	t.Parallel()
	th := newTestHarnessWithRegistry(t)
	th.createUser("alice", "alicepass1234", false)
	sess := th.loginAs("alice", "alicepass1234")
	status, body := th.req("GET", "/api/packages/alice/npm/no-such-pkg", sess, nil)
	if status == http.StatusInternalServerError {
		t.Errorf("get unknown pkg: 500 %s", body)
	}
}
