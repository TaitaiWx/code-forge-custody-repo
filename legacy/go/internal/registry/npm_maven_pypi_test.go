package registry

import (
	"net/http"
	"net/http/httptest"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
)

// Direct UT for the npm / maven / pypi handlers. Each follows the same
// pattern: anonymous read of unknown package clean 4xx; write without
// auth refused; protocol-specific endpoints don't 500.

func newNpm(t *testing.T) *NpmHandler {
	t.Helper()
	bs, st := newTestBlobStore(t)
	return NewNpmHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return nil, false // default: anon
	})
}

func newMaven(t *testing.T) *MavenHandler {
	t.Helper()
	bs, st := newTestBlobStore(t)
	return NewMavenHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return nil, false
	})
}

func newPyPI(t *testing.T) *PyPIHandler {
	t.Helper()
	bs, st := newTestBlobStore(t)
	return NewPyPIHandler(bs, st, func(r *http.Request) (*store.User, bool) {
		return nil, false
	})
}

// ---------------- npm ----------------

func TestNpm_GetUnknownPackage_NoCrash(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "GET", "/api/registry/npm/@scope/lib")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("npm unknown: 500")
	}
}

// Publishing without auth is refused. npm CLI `npm publish` does PUT
// with the tarball; without a registry token this must NOT succeed.
func TestNpm_PublishAnon_Refused(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "PUT", "/api/registry/npm/@scope/lib")
	if w.Code == http.StatusOK || w.Code == http.StatusCreated {
		t.Errorf("npm anon publish: %d (should refuse)", w.Code)
	}
}

// Tarball download (`/api/registry/npm/<pkg>/-/<file>.tgz`): unknown
// file is 404 not 500.
func TestNpm_TarballDownload_Unknown(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "GET", "/api/registry/npm/@scope/lib/-/lib-1.0.0.tgz")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("npm tarball unknown: 500")
	}
}

// Scoped packages: name with @scope/ prefix should be parsed correctly.
func TestNpm_ScopedPackageRouting(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "GET", "/api/registry/npm/@org/pkg-name")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("scoped npm: 500")
	}
}

// Unscoped packages: name without `@`.
func TestNpm_UnscopedPackageRouting(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "GET", "/api/registry/npm/lodash")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("unscoped npm: 500")
	}
}

// Root path /api/registry/npm with no package: protocol error, not 500.
func TestNpm_NoPackageName(t *testing.T) {
	h := newNpm(t)
	w := doRequest(t, h, "GET", "/api/registry/npm")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("npm no name: 500")
	}
}

// ---------------- maven ----------------

func TestMaven_GetUnknownArtifact(t *testing.T) {
	h := newMaven(t)
	w := doRequest(t, h, "GET",
		"/api/registry/maven/com/example/lib/1.0.0/lib-1.0.0.jar")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("maven unknown: 500")
	}
}

// PUT artifact without auth refused.
func TestMaven_PutAnon_Refused(t *testing.T) {
	h := newMaven(t)
	w := doRequest(t, h, "PUT",
		"/api/registry/maven/com/example/lib/1.0.0/lib-1.0.0.jar")
	if w.Code == http.StatusOK || w.Code == http.StatusCreated {
		t.Errorf("maven anon PUT: %d", w.Code)
	}
}

// Metadata XML download (maven-metadata.xml) on unknown artifact.
func TestMaven_MetadataXML_Unknown(t *testing.T) {
	h := newMaven(t)
	w := doRequest(t, h, "GET",
		"/api/registry/maven/com/example/lib/maven-metadata.xml")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("maven metadata: 500")
	}
}

// Deep package coordinates (org.apache.kafka style with many slashes).
func TestMaven_DeepCoordinates(t *testing.T) {
	h := newMaven(t)
	w := doRequest(t, h, "GET",
		"/api/registry/maven/org/apache/kafka/kafka-clients/3.5.0/kafka-clients-3.5.0.pom")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("maven deep coords: 500")
	}
}

// Checksum sibling files (.sha1, .md5). Should not 500.
func TestMaven_ChecksumFile(t *testing.T) {
	h := newMaven(t)
	w := doRequest(t, h, "GET",
		"/api/registry/maven/com/example/lib/1.0.0/lib-1.0.0.jar.sha1")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("maven checksum: 500")
	}
}

// ---------------- pypi ----------------

// `pip install` hits /api/registry/pypi/simple/<pkg>/ for the index
// page. Unknown package: 404, not 500.
func TestPyPI_SimpleIndex_Unknown(t *testing.T) {
	h := newPyPI(t)
	w := doRequest(t, h, "GET", "/api/registry/pypi/simple/no-such-pkg/")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("pypi simple unknown: 500")
	}
}

// PEP 503: /simple/ root index (list of packages). Doesn't 500.
func TestPyPI_SimpleRoot(t *testing.T) {
	h := newPyPI(t)
	w := doRequest(t, h, "GET", "/api/registry/pypi/simple/")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("pypi simple root: 500")
	}
}

// File download under /api/registry/pypi/packages/<file>: unknown.
func TestPyPI_FileDownload_Unknown(t *testing.T) {
	h := newPyPI(t)
	w := doRequest(t, h, "GET",
		"/api/registry/pypi/packages/no-such-package-1.0.0.tar.gz")
	if w.Code == http.StatusInternalServerError {
		t.Errorf("pypi file: 500")
	}
}

// Upload (POST to /api/registry/pypi/) without auth refused.
func TestPyPI_Upload_AnonRefused(t *testing.T) {
	h := newPyPI(t)
	w := doRequest(t, h, "POST", "/api/registry/pypi/")
	if w.Code == http.StatusOK || w.Code == http.StatusCreated {
		t.Errorf("pypi anon upload: %d", w.Code)
	}
}

// JSON metadata API (PEP 691).
func TestPyPI_JSONMetadata(t *testing.T) {
	h := newPyPI(t)
	r := httptest.NewRequest("GET", "/api/registry/pypi/simple/no-such/", nil)
	r.Header.Set("Accept", "application/vnd.pypi.simple.v1+json")
	w := httptest.NewRecorder()
	h.ServeHTTP(w, r)
	if w.Code == http.StatusInternalServerError {
		t.Errorf("pypi JSON metadata: 500")
	}
}
