package registry

import (
	"fmt"
	"html"
	"io"
	"mime/multipart"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/store"
)

// PyPIHandler implements the small subset of PEP 503 (Simple Repository API)
// + the legacy upload endpoint that twine uses:
//
//	GET  /simple/<owner>/             — HTML index of packages owned by <owner>
//	GET  /simple/<owner>/<name>/      — HTML list of file links for one package
//	POST /                            — twine upload (multipart with "name", "version", "content")
//	GET  /files/<owner>/<name>/<filename>  — download
//
// To install:  pip install --index-url https://forge.example.com/api/registry/pypi/simple/<owner>/  <name>
type PyPIHandler struct {
	bs       *BlobStore
	st       *store.Store
	authFn   func(r *http.Request) (*store.User, bool)
	registry string
}

func NewPyPIHandler(bs *BlobStore, st *store.Store, authFn func(r *http.Request) (*store.User, bool)) *PyPIHandler {
	return &PyPIHandler{bs: bs, st: st, authFn: authFn, registry: "pypi"}
}

func (h *PyPIHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	path := strings.TrimPrefix(r.URL.Path, "/api/registry/pypi")
	path = strings.TrimPrefix(path, "/")

	switch {
	case path == "" || path == "/":
		// Twine POSTs to root.
		if r.Method == "POST" {
			h.handleUpload(w, r)
			return
		}
		http.Error(w, "use /simple/<owner>/", http.StatusBadRequest)
	case strings.HasPrefix(path, "simple/"):
		h.handleSimple(w, r, strings.TrimPrefix(path, "simple/"))
	case strings.HasPrefix(path, "files/"):
		h.handleFile(w, r, strings.TrimPrefix(path, "files/"))
	default:
		http.NotFound(w, r)
	}
}

// handleSimple renders the PEP 503 HTML index. PyPI clients parse <a href> tags.
func (h *PyPIHandler) handleSimple(w http.ResponseWriter, r *http.Request, sub string) {
	parts := strings.Split(strings.TrimSuffix(sub, "/"), "/")
	if len(parts) == 1 {
		// /simple/<owner>/  — list of all packages owned by <owner>
		owner := parts[0]
		pkgs, _ := h.st.ListPackagesByOwner(r.Context(), owner)
		writeHTML(w, "Packages of "+owner, func(buf *strings.Builder) {
			for _, p := range pkgs {
				if p.Registry != h.registry {
					continue
				}
				href := normalizePyPIName(p.Name)
				fmt.Fprintf(buf, `<a href="%s/">%s</a><br/>`+"\n", href, html.EscapeString(p.Name))
			}
		})
		return
	}
	// /simple/<owner>/<name>/
	owner, name := parts[0], parts[1]
	pkg, err := h.st.GetPackage(r.Context(), owner, h.registry, "", name)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	if pkg.Visibility == "private" {
		user, _ := h.authFn(r)
		if user == nil || (user.ID != pkg.OwnerID && !user.IsAdmin) {
			h.unauth(w)
			return
		}
	}
	versions, _ := h.st.ListPackageVersions(r.Context(), pkg.ID)
	writeHTML(w, "Files of "+owner+"/"+name, func(buf *strings.Builder) {
		for _, v := range versions {
			// version field is encoded as "filename" — we stored the original
			// uploaded filename verbatim. PEP 503 wants <pkg>-<ver>.tar.gz.
			href := fmt.Sprintf("../../files/%s/%s/%s#sha256=%s",
				owner, name, v.Version, hexFromDigest(v.Digest))
			fmt.Fprintf(buf, `<a href="%s">%s</a><br/>`+"\n", href, html.EscapeString(v.Version))
		}
	})
}

func (h *PyPIHandler) handleFile(w http.ResponseWriter, r *http.Request, sub string) {
	parts := strings.SplitN(sub, "/", 3)
	if len(parts) != 3 {
		http.NotFound(w, r)
		return
	}
	owner, name, filename := parts[0], parts[1], parts[2]
	pkg, err := h.st.GetPackage(r.Context(), owner, h.registry, "", name)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	if pkg.Visibility == "private" {
		user, _ := h.authFn(r)
		if user == nil || (user.ID != pkg.OwnerID && !user.IsAdmin) {
			h.unauth(w)
			return
		}
	}
	v, err := h.st.GetPackageVersion(r.Context(), pkg.ID, filename)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	rc, sz, err := h.bs.ReadBlob(v.Digest)
	if err != nil {
		http.NotFound(w, r)
		return
	}
	defer rc.Close()
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", fmt.Sprintf("%d", sz))
	_, _ = io.Copy(w, rc)
}

// handleUpload — twine POSTs multipart/form-data with fields:
//
//	name, version, filetype, pyversion, md5_digest, content (file)
//
// We accept it, infer owner from the auth user.
func (h *PyPIHandler) handleUpload(w http.ResponseWriter, r *http.Request) {
	user, ok := h.authFn(r)
	if !ok || user == nil {
		h.unauth(w)
		return
	}
	if err := r.ParseMultipartForm(200 << 20); err != nil {
		http.Error(w, err.Error(), http.StatusBadRequest)
		return
	}
	name := r.FormValue("name")
	version := r.FormValue("version")
	if name == "" || version == "" {
		http.Error(w, "missing name/version", http.StatusBadRequest)
		return
	}
	file, header, err := r.FormFile("content")
	if err != nil {
		http.Error(w, "missing content file", http.StatusBadRequest)
		return
	}
	defer file.Close()
	pkg, err := h.st.UpsertPackage(r.Context(), user.ID, user.Username, h.registry, "", name)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	digest, sz, err := h.bs.WriteBlob(file)
	if err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	_ = h.st.UpsertBlob(r.Context(), digest, sz, "application/octet-stream")
	// version field stores the actual filename so we can serve it back.
	if _, err := h.st.UpsertPackageVersion(r.Context(), pkg.ID, header.Filename, digest, version, sz, user.ID); err != nil {
		http.Error(w, err.Error(), http.StatusInternalServerError)
		return
	}
	w.WriteHeader(http.StatusOK)
	_, _ = w.Write([]byte("OK"))
}

func writeHTML(w http.ResponseWriter, title string, body func(*strings.Builder)) {
	w.Header().Set("Content-Type", "text/html; charset=utf-8")
	var buf strings.Builder
	buf.WriteString(`<!DOCTYPE html><html><head><title>`)
	buf.WriteString(html.EscapeString(title))
	buf.WriteString(`</title></head><body>`)
	body(&buf)
	buf.WriteString(`</body></html>`)
	_, _ = w.Write([]byte(buf.String()))
}

func normalizePyPIName(s string) string {
	return strings.ToLower(strings.NewReplacer("_", "-", ".", "-").Replace(s))
}

func (h *PyPIHandler) unauth(w http.ResponseWriter) {
	w.Header().Set("WWW-Authenticate", `Basic realm="forged"`)
	http.Error(w, "auth required", http.StatusUnauthorized)
}

// keep import slot
var _ = (*multipart.Form)(nil)
