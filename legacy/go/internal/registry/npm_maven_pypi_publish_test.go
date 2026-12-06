package registry

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"mime/multipart"
	"net/http"
	"net/http/httptest"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
)

// Round 23 batch 2: full publish-then-fetch round-trip for the npm /
// maven / pypi handlers. The previous test file covered the anon /
// unknown-package error paths; this one drives the handlers through a
// real publish so each format's content-type, digest, and metadata
// path get exercised.

// authedAsOwner returns an authFn that always reports the given user as
// authed — drives the "publisher is namespace owner" branch.
func authedAsOwner(t *testing.T) (*BlobStore, *store.Store, *store.User, int64) {
	t.Helper()
	bs, st := newTestBlobStore(t)
	ctx := context.Background()
	uid, err := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	if err != nil {
		t.Fatalf("user: %v", err)
	}
	u := &store.User{ID: uid, Username: "alice"}
	return bs, st, u, uid
}

// ---------------- npm: publish + get round-trip ----------------

// `npm publish` PUTs a fat JSON body with a base64 tarball attachment.
// After publish, GET on /<owner>/<name> returns the package doc with the
// version + dist URLs.
func TestNpm_PublishAsOwner_Roundtrip(t *testing.T) {
	bs, st, u, _ := authedAsOwner(t)
	h := NewNpmHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return u, true
	})

	tarBytes := []byte("fake tarball content")
	tarB64 := base64.StdEncoding.EncodeToString(tarBytes)
	body := map[string]any{
		"name": "alice/mylib",
		"versions": map[string]any{
			"1.0.0": map[string]any{"name": "alice/mylib", "version": "1.0.0"},
		},
		"_attachments": map[string]any{
			"mylib-1.0.0.tgz": map[string]any{"data": tarB64},
		},
	}
	raw, _ := json.Marshal(body)
	r := httptest.NewRequest("PUT", "/api/registry/npm/alice/mylib", bytes.NewReader(raw))
	r.Header.Set("Content-Type", "application/json")
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusCreated {
		t.Fatalf("publish: %d %s", w.Code, w.Body.String())
	}

	// Now GET the package doc — must contain version 1.0.0 + a tarball URL.
	r2 := httptest.NewRequest("GET", "/api/registry/npm/alice/mylib", nil)
	w2 := httptest.NewRecorder()
	h.ServeHTTP(w2, r2)
	if w2.Code != http.StatusOK {
		t.Fatalf("get: %d %s", w2.Code, w2.Body.String())
	}
	if !strings.Contains(w2.Body.String(), `"1.0.0"`) {
		t.Errorf("doc missing version: %s", w2.Body.String())
	}
	if !strings.Contains(w2.Body.String(), `mylib-1.0.0.tgz`) {
		t.Errorf("doc missing tarball URL: %s", w2.Body.String())
	}
	sum := sha256.Sum256(tarBytes)
	integrity := "sha256-" + base64.StdEncoding.EncodeToString(sum[:])
	var published npmPackageDoc
	if err := json.Unmarshal(w2.Body.Bytes(), &published); err != nil {
		t.Fatal(err)
	}
	dist, ok := published.Versions["1.0.0"]["dist"].(map[string]any)
	if !ok || dist["integrity"] != integrity {
		t.Fatalf("tarball integrity = %+v, want %q", dist, integrity)
	}

	// Tarball download returns the bytes we published.
	r3 := httptest.NewRequest("GET",
		"/api/registry/npm/alice/mylib/-/mylib-1.0.0.tgz", nil)
	w3 := httptest.NewRecorder()
	h.ServeHTTP(w3, r3)
	if w3.Code != http.StatusOK {
		t.Fatalf("tarball get: %d", w3.Code)
	}
	if !bytes.Equal(w3.Body.Bytes(), tarBytes) {
		t.Errorf("tarball bytes mismatch")
	}
}

// Whoami returns the username for the authed token.
func TestNpm_Whoami_AuthedReturnsUser(t *testing.T) {
	bs, st, u, _ := authedAsOwner(t)
	h := NewNpmHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return u, true
	})
	r := httptest.NewRequest("GET", "/api/registry/npm/-/whoami", nil)
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusOK {
		t.Fatalf("whoami: %d", w.Code)
	}
	if !strings.Contains(w.Body.String(), `"username":"alice"`) {
		t.Errorf("whoami body: %s", w.Body.String())
	}
}

// Whoami anon → 401.
func TestNpm_Whoami_AnonRefused(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "GET", "/api/registry/npm/-/whoami")
	if w.Code != http.StatusUnauthorized {
		t.Errorf("whoami anon: %d", w.Code)
	}
}

// Ping is anon-OK (npm CLI uses it to test connectivity).
func TestNpm_Ping_AnonOK(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "GET", "/api/registry/npm/-/ping")
	if w.Code != http.StatusOK {
		t.Errorf("ping: %d", w.Code)
	}
}

// Login: anon → 401, authed → 201 with placeholder token.
func TestNpm_Login_AnonRefused(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "POST", "/api/registry/npm/-/v1/login")
	if w.Code != http.StatusUnauthorized {
		t.Errorf("npm login anon: %d", w.Code)
	}
}

func TestNpm_Login_AuthedReturnsToken(t *testing.T) {
	bs, st, u, _ := authedAsOwner(t)
	h := NewNpmHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return u, true
	})
	r := httptest.NewRequest("POST", "/api/registry/npm/-/v1/login", nil)
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusCreated {
		t.Errorf("npm login authed: %d %s", w.Code, w.Body.String())
	}
}

// Publish from a different user fails — must be namespace owner.
func TestNpm_PublishCrossUser_Refused(t *testing.T) {
	bs, st, _, _ := authedAsOwner(t)
	ctx := context.Background()
	bobID, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass1234567", false)
	bob := &store.User{ID: bobID, Username: "bob"}
	h := NewNpmHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return bob, true
	})
	body := map[string]any{
		"name": "alice/mylib",
		"versions": map[string]any{
			"1.0.0": map[string]any{},
		},
		"_attachments": map[string]any{
			"mylib-1.0.0.tgz": map[string]any{"data": base64.StdEncoding.EncodeToString([]byte("x"))},
		},
	}
	raw, _ := json.Marshal(body)
	r := httptest.NewRequest("PUT", "/api/registry/npm/alice/mylib", bytes.NewReader(raw))
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusForbidden {
		t.Errorf("cross-user publish: %d", w.Code)
	}
}

// Unpublish requires owner; anon refused with 403.
func TestNpm_Unpublish_AnonRefused(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "DELETE", "/api/registry/npm/alice/mylib/-rev/abc")
	if w.Code != http.StatusForbidden {
		t.Errorf("unpublish anon: %d", w.Code)
	}
}

// Publish with malformed JSON body returns 400.
func TestNpm_Publish_BadJSON(t *testing.T) {
	bs, st, u, _ := authedAsOwner(t)
	h := NewNpmHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return u, true
	})
	r := httptest.NewRequest("PUT", "/api/registry/npm/alice/mylib",
		strings.NewReader("not json"))
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusBadRequest {
		t.Errorf("bad json: %d", w.Code)
	}
}

// Publish without attachment returns 400.
func TestNpm_Publish_MissingAttachment(t *testing.T) {
	bs, st, u, _ := authedAsOwner(t)
	h := NewNpmHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return u, true
	})
	body := map[string]any{
		"name":         "alice/mylib",
		"versions":     map[string]any{"1.0.0": map[string]any{}},
		"_attachments": map[string]any{},
	}
	raw, _ := json.Marshal(body)
	r := httptest.NewRequest("PUT", "/api/registry/npm/alice/mylib", bytes.NewReader(raw))
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusBadRequest {
		t.Errorf("missing attachment: %d", w.Code)
	}
}

// ---------------- maven: publish + get round-trip ----------------

func TestMaven_PutAsOwner_Roundtrip(t *testing.T) {
	bs, st, u, _ := authedAsOwner(t)
	h := NewMavenHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return u, true
	})

	// PUT a jar.
	jarBytes := []byte("not a real jar, just bytes")
	r := httptest.NewRequest("PUT",
		"/api/registry/maven/alice/com/example/lib/1.0.0/lib-1.0.0.jar",
		bytes.NewReader(jarBytes))
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusCreated {
		t.Fatalf("put: %d %s", w.Code, w.Body.String())
	}

	// GET it back: bytes verbatim.
	r2 := httptest.NewRequest("GET",
		"/api/registry/maven/alice/com/example/lib/1.0.0/lib-1.0.0.jar", nil)
	w2 := httptest.NewRecorder()
	h.ServeHTTP(w2, r2)
	if w2.Code != http.StatusOK {
		t.Fatalf("get: %d", w2.Code)
	}
	if !bytes.Equal(w2.Body.Bytes(), jarBytes) {
		t.Errorf("body mismatch")
	}
	// Content-Length header set.
	if got := w2.Header().Get("Content-Length"); got != fmt.Sprintf("%d", len(jarBytes)) {
		t.Errorf("content-length: %s", got)
	}

	// HEAD returns same metadata, no body.
	r3 := httptest.NewRequest("HEAD",
		"/api/registry/maven/alice/com/example/lib/1.0.0/lib-1.0.0.jar", nil)
	w3 := httptest.NewRecorder()
	h.ServeHTTP(w3, r3)
	if w3.Code != http.StatusOK {
		t.Errorf("head: %d", w3.Code)
	}
	if len(w3.Body.Bytes()) != 0 {
		t.Errorf("HEAD body should be empty: %s", w3.Body.String())
	}
}

// PUT from a different user → 403.
func TestMaven_PutCrossUser_Refused(t *testing.T) {
	bs, st, _, _ := authedAsOwner(t)
	ctx := context.Background()
	bobID, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass1234567", false)
	bob := &store.User{ID: bobID, Username: "bob"}
	h := NewMavenHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return bob, true
	})
	r := httptest.NewRequest("PUT",
		"/api/registry/maven/alice/com/example/lib/1.0.0/lib-1.0.0.jar",
		bytes.NewReader([]byte("x")))
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusForbidden {
		t.Errorf("cross-user PUT: %d", w.Code)
	}
}

// Unknown method on a valid-shape URL → 405.
func TestMaven_UnknownMethod_405(t *testing.T) {
	h := newMaven(t)
	r := httptest.NewRequest("PATCH",
		"/api/registry/maven/alice/com/example/lib/1.0.0/lib-1.0.0.jar", nil)
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusMethodNotAllowed {
		t.Errorf("PATCH on maven: %d", w.Code)
	}
}

// Short path (< 5 parts) → 400.
func TestMaven_ShortPath_400(t *testing.T) {
	h := newMaven(t)
	w := doRequest(t, h, "GET", "/api/registry/maven/alice/foo")
	if w.Code != http.StatusBadRequest {
		t.Errorf("short path: %d", w.Code)
	}
}

// ---------------- pypi: upload via twine multipart ----------------

func TestPyPI_UploadAsAuthed_Roundtrip(t *testing.T) {
	bs, st, u, _ := authedAsOwner(t)
	h := NewPyPIHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return u, true
	})

	// Build twine-style multipart body.
	wheelBytes := []byte("PK\x03\x04 fake wheel bytes")
	var buf bytes.Buffer
	mw := multipart.NewWriter(&buf)
	_ = mw.WriteField("name", "mypkg")
	_ = mw.WriteField("version", "0.1.0")
	_ = mw.WriteField("filetype", "bdist_wheel")
	part, _ := mw.CreateFormFile("content", "mypkg-0.1.0-py3-none-any.whl")
	_, _ = part.Write(wheelBytes)
	mw.Close()

	r := httptest.NewRequest("POST", "/api/registry/pypi/", &buf)
	r.Header.Set("Content-Type", mw.FormDataContentType())
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusOK {
		t.Fatalf("upload: %d %s", w.Code, w.Body.String())
	}

	// /simple/<owner>/ → index HTML with the package listed.
	r2 := httptest.NewRequest("GET", "/api/registry/pypi/simple/alice/", nil)
	w2 := httptest.NewRecorder()
	h.ServeHTTP(w2, r2)
	if w2.Code != http.StatusOK {
		t.Fatalf("simple owner: %d %s", w2.Code, w2.Body.String())
	}
	if !strings.Contains(w2.Body.String(), "mypkg") {
		t.Errorf("simple index missing package: %s", w2.Body.String())
	}

	// /simple/<owner>/<name>/ → file list.
	r3 := httptest.NewRequest("GET", "/api/registry/pypi/simple/alice/mypkg/", nil)
	w3 := httptest.NewRecorder()
	h.ServeHTTP(w3, r3)
	if w3.Code != http.StatusOK {
		t.Fatalf("simple pkg: %d", w3.Code)
	}
	if !strings.Contains(w3.Body.String(), ".whl") {
		t.Errorf("simple pkg missing wheel link: %s", w3.Body.String())
	}

	// /files/<owner>/<name>/<filename> → wheel bytes.
	r4 := httptest.NewRequest("GET",
		"/api/registry/pypi/files/alice/mypkg/mypkg-0.1.0-py3-none-any.whl", nil)
	w4 := httptest.NewRecorder()
	h.ServeHTTP(w4, r4)
	if w4.Code != http.StatusOK {
		t.Fatalf("file get: %d", w4.Code)
	}
	if !bytes.Equal(w4.Body.Bytes(), wheelBytes) {
		t.Errorf("wheel body mismatch")
	}
}

// Upload missing name/version → 400.
func TestPyPI_UploadMissingFields_400(t *testing.T) {
	bs, st, u, _ := authedAsOwner(t)
	h := NewPyPIHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return u, true
	})
	var buf bytes.Buffer
	mw := multipart.NewWriter(&buf)
	_ = mw.WriteField("filetype", "sdist")
	mw.Close()
	r := httptest.NewRequest("POST", "/api/registry/pypi/", &buf)
	r.Header.Set("Content-Type", mw.FormDataContentType())
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusBadRequest {
		t.Errorf("missing fields: %d", w.Code)
	}
}

// Upload missing content file → 400.
func TestPyPI_UploadMissingContent_400(t *testing.T) {
	bs, st, u, _ := authedAsOwner(t)
	h := NewPyPIHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return u, true
	})
	var buf bytes.Buffer
	mw := multipart.NewWriter(&buf)
	_ = mw.WriteField("name", "pkg")
	_ = mw.WriteField("version", "0.1.0")
	mw.Close()
	r := httptest.NewRequest("POST", "/api/registry/pypi/", &buf)
	r.Header.Set("Content-Type", mw.FormDataContentType())
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code != http.StatusBadRequest {
		t.Errorf("missing content: %d", w.Code)
	}
}

// Unknown root path (not POST, not /simple, not /files) returns 400.
func TestPyPI_RootGet_400(t *testing.T) {
	h := newPyPI(t)
	w := doRequest(t, h, "GET", "/api/registry/pypi/")
	if w.Code != http.StatusBadRequest {
		t.Errorf("root GET: %d", w.Code)
	}
}

// Default branch (unknown verb): 404.
func TestPyPI_UnknownPath_404(t *testing.T) {
	h := newPyPI(t)
	w := doRequest(t, h, "GET", "/api/registry/pypi/garbage/")
	if w.Code != http.StatusNotFound {
		t.Errorf("unknown path: %d", w.Code)
	}
}

// normalizePyPIName: dots and underscores collapse to hyphens, lowercased.
func TestPyPI_NormalizeName(t *testing.T) {
	cases := []struct{ in, want string }{
		{"Foo_Bar", "foo-bar"},
		{"My.Package", "my-package"},
		{"a_b.c_d", "a-b-c-d"},
		{"already-lower", "already-lower"},
	}
	for _, c := range cases {
		if got := normalizePyPIName(c.in); got != c.want {
			t.Errorf("normalize(%q) = %q, want %q", c.in, got, c.want)
		}
	}
}
