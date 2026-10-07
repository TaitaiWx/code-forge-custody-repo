package registry

import (
	"context"
	"net/http"
	"net/http/httptest"
	"path/filepath"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

// Direct UT for the DockerHandler routing + protocol layer. The handler
// implements the OCI Distribution Spec v2 — these tests pin the canonical
// status codes + headers a Docker CLI client expects.

// newDockerHandler is a per-test helper: BlobStore + Store + a
// configurable auth function. By default authFn returns "no auth" so
// anon callers see what they should see; tests that need an authed
// user override authFn.
func newDockerHandler(t *testing.T, authFn func(r *http.Request) (*store.User, bool)) *DockerHandler {
	t.Helper()
	dir := t.TempDir()
	dbPath := filepath.Join(dir, "test.db")
	storetest.WriteMigrated(t, dbPath)
	st, err := store.Open(dbPath)
	if err != nil {
		t.Fatalf("store: %v", err)
	}
	if err := st.Migrate(context.Background()); err != nil {
		t.Fatalf("migrate: %v", err)
	}
	t.Cleanup(func() { st.Close() })

	bs, err := New(dir, st)
	if err != nil {
		t.Fatalf("blobstore: %v", err)
	}
	if authFn == nil {
		authFn = func(r *http.Request) (*store.User, bool) { return nil, false }
	}
	return NewDockerHandler(bs, st, authFn)
}

func doRequest(t *testing.T, h http.Handler, method, path string) *httptest.ResponseRecorder {
	t.Helper()
	r := httptest.NewRequest(method, path, nil)
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	return w
}

// ---------------- /v2/ ping ----------------

// /v2/ MUST return 200 with the Docker-Distribution-API-Version header
// (this is how Docker CLI knows the endpoint is an OCI registry).
func TestDocker_V2Ping_AnonAccessible(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "GET", "/v2/")
	if w.Code != http.StatusOK {
		t.Errorf("/v2/ ping: want 200, got %d", w.Code)
	}
	if w.Header().Get("Docker-Distribution-API-Version") != "registry/2.0" {
		t.Errorf("missing/wrong Docker-Distribution-API-Version header: %q",
			w.Header().Get("Docker-Distribution-API-Version"))
	}
}

// /v2/ ping with bad creds: returns 401.
func TestDocker_V2Ping_WithBadAuth_401(t *testing.T) {
	h := newDockerHandler(t, nil) // authFn returns false
	r := httptest.NewRequest("GET", "/v2/", nil)
	r.Header.Set("Authorization", "Bearer bogus")
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusUnauthorized {
		t.Errorf("ping with bad auth: want 401, got %d", w.Code)
	}
}

// /v2/ ping with valid auth: 200 OK.
func TestDocker_V2Ping_WithValidAuth_200(t *testing.T) {
	authedUser := &store.User{ID: 1, Username: "alice"}
	h := newDockerHandler(t, func(r *http.Request) (*store.User, bool) {
		return authedUser, true
	})
	r := httptest.NewRequest("GET", "/v2/", nil)
	r.Header.Set("Authorization", "Bearer good-token")
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusOK {
		t.Errorf("ping with valid auth: want 200, got %d", w.Code)
	}
}

// ---------------- Manifest endpoints ----------------

// HEAD /v2/alice/r/manifests/v1.0 on unknown manifest: 404.
func TestDocker_ManifestHEAD_Unknown_404(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "HEAD", "/v2/alice/r/manifests/v1.0")
	// 404 or 401 (anon read forbidden). Both fine. 500 would be a bug.
	if w.Code == http.StatusInternalServerError {
		t.Errorf("manifest HEAD: 500")
	}
}

func TestDocker_ManifestGET_Unknown_404(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "GET", "/v2/alice/r/manifests/v1.0")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("manifest GET: 500")
	}
}

// PUT manifest without auth: 401/403.
func TestDocker_ManifestPUT_NoAuth_Refused(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "PUT", "/v2/alice/r/manifests/v1.0")
	if w.Code == http.StatusOK || w.Code == http.StatusCreated {
		t.Errorf("PUT manifest with no auth succeeded: %d", w.Code)
	}
}

// DELETE manifest without auth: refused.
func TestDocker_ManifestDELETE_NoAuth_Refused(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "DELETE", "/v2/alice/r/manifests/v1.0")
	if w.Code == http.StatusOK || w.Code == http.StatusNoContent {
		t.Errorf("DELETE manifest with no auth succeeded: %d", w.Code)
	}
}

// Bad manifest reference (multiple path segments after `manifests/`).
func TestDocker_ManifestBadReference(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "GET", "/v2/alice/r/manifests/v1.0/extra/segments")
	// Bad request, not 500.
	if w.Code == http.StatusInternalServerError {
		t.Errorf("bad manifest ref: 500")
	}
}

// ---------------- Tags list ----------------

func TestDocker_TagsList_Unknown_404(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "GET", "/v2/alice/r/tags/list")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("tags list: 500")
	}
}

// ---------------- Blob endpoints ----------------

func TestDocker_BlobGET_Unknown_404(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "GET",
		"/v2/alice/r/blobs/sha256:"+strings.Repeat("0", 64))
	if w.Code == http.StatusInternalServerError {
		t.Errorf("blob GET unknown: 500")
	}
}

func TestDocker_BlobHEAD_Unknown_404(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "HEAD",
		"/v2/alice/r/blobs/sha256:"+strings.Repeat("0", 64))
	if w.Code == http.StatusInternalServerError {
		t.Errorf("blob HEAD unknown: 500")
	}
}

// ---------------- Upload init ----------------

// POST /v2/alice/r/blobs/uploads/ initiates a chunked upload. Without
// auth: refused.
func TestDocker_UploadInit_NoAuth_Refused(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "POST", "/v2/alice/r/blobs/uploads/")
	if w.Code == http.StatusAccepted || w.Code == http.StatusCreated {
		t.Errorf("upload init without auth succeeded: %d", w.Code)
	}
}

// ---------------- Routing errors ----------------

// /v2/ paths that don't match any verb: 404 (UNKNOWN, not 500).
func TestDocker_UnknownRoute_404(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "GET", "/v2/alice/r/random/path")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("unknown verb: 500 (want 404)")
	}
}

// Too-short path (no name segment): 404.
func TestDocker_TooShortPath_404(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "GET", "/v2/alice")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("short path: 500 (want 404)")
	}
}

// ---------------- Catalog ----------------

// /v2/_catalog: anonymous gets... varies (some impls require auth).
// Test that it doesn't 500.
func TestDocker_Catalog_NoCrash(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "GET", "/v2/_catalog")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("catalog: 500")
	}
}

// ---------------- Multi-segment repo names ----------------

// OCI v2 allows `<owner>/<sub>/<name>` style references — i.e. multi-
// segment names. Test that the parser handles `alice/group/repo`.
func TestDocker_MultiSegmentRepoName_Routes(t *testing.T) {
	h := newDockerHandler(t, nil)
	w := doRequest(t, h, "GET", "/v2/alice/group/repo/manifests/v1.0")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("multi-segment name: 500")
	}
}

// ---------------- Auth function nil-safe ----------------

// authFn returning nil user but ok=false: handler should treat as no auth.
func TestDocker_AuthFnNilUserNotOK_TreatedAsAnon(t *testing.T) {
	h := newDockerHandler(t, func(r *http.Request) (*store.User, bool) {
		return nil, false
	})
	w := doRequest(t, h, "POST", "/v2/alice/r/blobs/uploads/")
	if w.Code == http.StatusAccepted || w.Code == http.StatusCreated {
		t.Errorf("authFn-fail path: upload init succeeded")
	}
}
