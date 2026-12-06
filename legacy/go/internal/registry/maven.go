package registry

import (
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/store"
)

// MavenHandler implements a basic Maven 2 repository protocol:
//
//	GET/PUT /<owner>/<groupId-with-slashes>/<artifactId>/<version>/<artifactId>-<version>.<ext>
//	GET     /<owner>/<groupId>/<artifactId>/maven-metadata.xml
//
// Maven groups use dots in dependency declarations but slashes in URLs:
//
//	com.example:foo:1.0  →  /<owner>/com/example/foo/1.0/foo-1.0.jar
//
// <owner> is a user or organization namespace. To consume from
// Java/Gradle/Maven, point the build at:
//
//	https://forge.example.com/api/registry/maven/<owner>/
type MavenHandler struct {
	bs       *BlobStore
	st       *store.Store
	authFn   func(r *http.Request) (*store.User, bool)
	registry string
}

func NewMavenHandler(bs *BlobStore, st *store.Store, authFn func(r *http.Request) (*store.User, bool)) *MavenHandler {
	return &MavenHandler{bs: bs, st: st, authFn: authFn, registry: "maven"}
}

func (h *MavenHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	path := strings.TrimPrefix(r.URL.Path, "/api/registry/maven")
	path = strings.TrimPrefix(path, "/")

	// Need at least: <owner>/<group...>/<artifactId>/<version>/<filename>
	parts := strings.Split(path, "/")
	if len(parts) < 5 {
		http.Error(w, "bad path", http.StatusBadRequest)
		return
	}
	owner := parts[0]
	filename := parts[len(parts)-1]
	version := parts[len(parts)-2]
	artifact := parts[len(parts)-3]
	groupID := strings.Join(parts[1:len(parts)-3], ".")

	switch r.Method {
	case "GET", "HEAD":
		h.handleGet(w, r, owner, groupID, artifact, version, filename, r.Method == "GET")
	case "PUT":
		h.handlePut(w, r, owner, groupID, artifact, version, filename)
	default:
		http.Error(w, "method not allowed", http.StatusMethodNotAllowed)
	}
}

// metaKey gives us a per-(owner, group, artifact, version, file) lookup key
// stored as the SQL "version" field, since Maven distributes multiple files
// (jar, pom, sources, javadoc, .sha1, .md5) per version.
func metaKey(version, filename string) string {
	return version + "/" + filename
}

func (h *MavenHandler) handleGet(w http.ResponseWriter, r *http.Request, owner, group, artifact, version, filename string, body bool) {
	pkg, err := h.st.GetPackage(r.Context(), owner, h.registry, group, artifact)
	if err != nil {
		http.Error(w, "not found", http.StatusNotFound)
		return
	}
	if pkg.Visibility == "private" {
		user, _ := h.authFn(r)
		if user == nil || !h.st.CanReadPackage(r.Context(), pkg, user.ID, user.IsAdmin) {
			h.unauth(w)
			return
		}
	}
	v, err := h.st.GetPackageVersion(r.Context(), pkg.ID, metaKey(version, filename))
	if err != nil {
		http.Error(w, "not found", http.StatusNotFound)
		return
	}
	rc, sz, err := h.bs.ReadBlob(v.Digest)
	if err != nil {
		http.Error(w, "not found", http.StatusNotFound)
		return
	}
	defer rc.Close()
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", fmt.Sprintf("%d", sz))
	if !body {
		return
	}
	_, _ = io.Copy(w, rc)
}

func (h *MavenHandler) handlePut(w http.ResponseWriter, r *http.Request, owner, group, artifact, version, filename string) {
	user, ok := h.authFn(r)
	if !ok || user == nil {
		h.unauth(w)
		return
	}
	pkg, err := h.st.PublishPackage(r.Context(), user, owner, h.registry, group, artifact)
	if errors.Is(err, store.ErrNotFound) || errors.Is(err, store.ErrPackagePermission) {
		http.Error(w, "forbidden", http.StatusForbidden)
		return
	}
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	v := store.PackageVersion{PackageID: pkg.ID, Version: metaKey(version, filename), UploadedBy: user.ID}
	if _, err := h.bs.publishVersion(r.Context(), r.Body, v, "application/octet-stream"); err != nil {
		if errors.Is(err, store.ErrStorageQuotaExceeded) {
			http.Error(w, err.Error(), http.StatusInsufficientStorage)
			return
		}
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	w.WriteHeader(http.StatusCreated)
}

func (h *MavenHandler) unauth(w http.ResponseWriter) {
	w.Header().Set("WWW-Authenticate", `Basic realm="forged"`)
	http.Error(w, "auth required", http.StatusUnauthorized)
}
