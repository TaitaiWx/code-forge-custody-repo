package registry

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strings"

	"github.com/fengwenxuan/forged/internal/store"
)

// NpmHandler implements a small but functional npm registry:
//
//	GET  /<package>                              — package metadata (versions[])
//	GET  /<package>/-/<tarball>                  — download a tarball
//	PUT  /<package>                              — publish (npm publish)
//	POST /-/v1/login                             — token issue (npm login)
//	GET  /-/whoami                               — auth check
//
// Authentication: Bearer token (registry token from settings).
// `<package>` is `<owner>/<name>` (forged uses the owner namespace, never the
// global flat namespace, to avoid public name collisions).
type NpmHandler struct {
	bs       *BlobStore
	st       *store.Store
	authFn   func(r *http.Request) (*store.User, bool)
	registry string
}

func NewNpmHandler(bs *BlobStore, st *store.Store, authFn func(r *http.Request) (*store.User, bool)) *NpmHandler {
	return &NpmHandler{bs: bs, st: st, authFn: authFn, registry: "npm"}
}

func (h *NpmHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	path := strings.TrimPrefix(r.URL.Path, "/api/registry/npm")
	path = strings.TrimPrefix(path, "/")

	if path == "-/whoami" {
		user, ok := h.authFn(r)
		if !ok || user == nil {
			h.err(w, http.StatusUnauthorized, "EUNAUTHORIZED", "no auth")
			return
		}
		writeJSON(w, http.StatusOK, map[string]any{"username": user.Username})
		return
	}
	if path == "-/v1/login" && r.Method == "POST" {
		h.handleLogin(w, r)
		return
	}
	if path == "-/ping" {
		writeJSON(w, http.StatusOK, map[string]any{})
		return
	}

	owner, name, sub, ok := splitNpmPath(path)
	if !ok {
		h.err(w, http.StatusNotFound, "EROUTE", "unknown route")
		return
	}
	switch {
	case sub == "" && r.Method == "GET":
		h.handleGetPackage(w, r, owner, name)
	case sub == "" && r.Method == "PUT":
		h.handlePublish(w, r, owner, name)
	case strings.HasPrefix(sub, "-/") && r.Method == "GET":
		// /<owner>/<name>/-/tarball-name.tgz
		h.handleGetTarball(w, r, owner, name, strings.TrimPrefix(sub, "-/"))
	case strings.HasPrefix(sub, "-rev/") && r.Method == "DELETE":
		h.handleUnpublish(w, r, owner, name)
	default:
		h.err(w, http.StatusNotFound, "EROUTE", "unknown verb")
	}
}

// splitNpmPath splits "<owner>/<name>" or "<owner>/<name>/-/<tarball>".
func splitNpmPath(p string) (owner, name, sub string, ok bool) {
	parts := strings.SplitN(p, "/", 3)
	if len(parts) < 2 {
		return "", "", "", false
	}
	return parts[0], parts[1], joinFrom(parts, 2), true
}
func joinFrom(parts []string, i int) string {
	if i >= len(parts) {
		return ""
	}
	return strings.Join(parts[i:], "/")
}

// ---------- handlers ----------

type npmPackageDoc struct {
	Name        string                    `json:"name"`
	Description string                    `json:"description,omitempty"`
	DistTags    map[string]string         `json:"dist-tags,omitempty"`
	Versions    map[string]map[string]any `json:"versions"`
	Time        map[string]string         `json:"time,omitempty"`
}

func (h *NpmHandler) handleGetPackage(w http.ResponseWriter, r *http.Request, owner, name string) {
	pkg, err := h.st.GetPackage(r.Context(), strings.TrimPrefix(owner, "@"), h.registry, "", name)
	if err != nil {
		h.err(w, http.StatusNotFound, "ENOENT", "package not found")
		return
	}
	if pkg.Visibility == "private" {
		user, _ := h.authFn(r)
		if user == nil || !h.st.CanReadPackage(r.Context(), pkg, user.ID, user.IsAdmin) {
			h.err(w, http.StatusUnauthorized, "EUNAUTHORIZED", "auth required")
			return
		}
	}
	versions, _ := h.st.ListPackageVersions(r.Context(), pkg.ID)
	doc := npmPackageDoc{
		Name:        owner + "/" + name,
		Description: pkg.Description,
		Versions:    map[string]map[string]any{},
		Time:        map[string]string{},
		DistTags:    map[string]string{},
	}
	var latest string
	for _, v := range versions {
		var meta map[string]any
		if v.Metadata != "" {
			_ = json.Unmarshal([]byte(v.Metadata), &meta)
		}
		if meta == nil {
			meta = map[string]any{}
		}
		meta["name"] = doc.Name
		meta["version"] = v.Version
		dist := map[string]string{"tarball": tarballURL(r, owner, name, v.Version)}
		if sum, ok := strings.CutPrefix(v.Digest, "sha256:"); ok {
			if digest, err := hex.DecodeString(sum); err == nil && len(digest) == sha256.Size {
				dist["integrity"] = "sha256-" + base64.StdEncoding.EncodeToString(digest)
			}
		}
		meta["dist"] = dist
		doc.Versions[v.Version] = meta
		doc.Time[v.Version] = v.UploadedAt.UTC().Format("2006-01-02T15:04:05.000Z")
		if latest == "" || v.UploadedAt.After(versions[0].UploadedAt) {
			latest = v.Version
		}
	}
	if latest != "" {
		doc.DistTags["latest"] = latest
	}
	writeJSON(w, http.StatusOK, doc)
}

func (h *NpmHandler) handleGetTarball(w http.ResponseWriter, r *http.Request, owner, name, tarball string) {
	pkg, err := h.st.GetPackage(r.Context(), strings.TrimPrefix(owner, "@"), h.registry, "", name)
	if err != nil {
		h.err(w, http.StatusNotFound, "ENOENT", "package not found")
		return
	}
	if pkg.Visibility == "private" {
		user, _ := h.authFn(r)
		if user == nil || !h.st.CanReadPackage(r.Context(), pkg, user.ID, user.IsAdmin) {
			h.err(w, http.StatusUnauthorized, "EUNAUTHORIZED", "auth required")
			return
		}
	}
	// Strip "<name>-<version>.tgz" → version
	tarball = strings.TrimSuffix(tarball, ".tgz")
	tarball = strings.TrimPrefix(tarball, name+"-")
	v, err := h.st.GetPackageVersion(r.Context(), pkg.ID, tarball)
	if err != nil {
		h.err(w, http.StatusNotFound, "ENOENT", "version not found")
		return
	}
	rc, sz, err := h.bs.ReadBlob(v.Digest)
	if err != nil {
		h.err(w, http.StatusNotFound, "ENOENT", err.Error())
		return
	}
	defer rc.Close()
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", fmt.Sprintf("%d", sz))
	_, _ = io.Copy(w, rc)
}

// handlePublish accepts the "fat" PUT body: { name, _attachments: { tar.tgz: {data: base64} }, versions: { x.y.z: {...} } }
func (h *NpmHandler) handlePublish(w http.ResponseWriter, r *http.Request, owner, name string) {
	user, ok := h.authFn(r)
	if !ok || user == nil {
		h.err(w, http.StatusUnauthorized, "EUNAUTHORIZED", "auth required")
		return
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, 200<<20)) // 200 MiB hard cap
	if err != nil {
		h.err(w, http.StatusBadRequest, "EBADREQ", err.Error())
		return
	}
	var doc struct {
		Name        string                    `json:"name"`
		Description string                    `json:"description"`
		Versions    map[string]map[string]any `json:"versions"`
		Attachments map[string]struct {
			Data string `json:"data"`
		} `json:"_attachments"`
	}
	if err := json.Unmarshal(body, &doc); err != nil {
		h.err(w, http.StatusBadRequest, "EBADREQ", "bad json: "+err.Error())
		return
	}
	pkg, err := h.st.PublishPackage(r.Context(), user, strings.TrimPrefix(owner, "@"), h.registry, "", name)
	if errors.Is(err, store.ErrNotFound) || errors.Is(err, store.ErrPackagePermission) {
		h.err(w, http.StatusForbidden, "EFORBIDDEN", "package write access required")
		return
	}
	if err != nil {
		h.err(w, http.StatusInternalServerError, "EINTERNAL", err.Error())
		return
	}
	for ver, meta := range doc.Versions {
		// Publish one at a time. Common case is one version per PUT.
		var tarBytes []byte
		for _, att := range doc.Attachments {
			data, err := base64.StdEncoding.DecodeString(att.Data)
			if err == nil {
				tarBytes = data
				break
			}
		}
		if tarBytes == nil {
			h.err(w, http.StatusBadRequest, "EBADTAR", "missing attachment")
			return
		}
		metaJSON, _ := json.Marshal(meta)
		version := store.PackageVersion{PackageID: pkg.ID, Version: ver, Metadata: string(metaJSON), UploadedBy: user.ID}
		if _, err := h.bs.publishVersion(r.Context(), bytes.NewReader(tarBytes), version, "application/octet-stream"); err != nil {
			if errors.Is(err, store.ErrStorageQuotaExceeded) {
				h.err(w, http.StatusInsufficientStorage, "EQUOTA", err.Error())
				return
			}
			h.err(w, http.StatusInternalServerError, "EINTERNAL", err.Error())
			return
		}
	}
	writeJSON(w, http.StatusCreated, map[string]any{"ok": true})
}

func (h *NpmHandler) handleUnpublish(w http.ResponseWriter, r *http.Request, owner, name string) {
	user, ok := h.authFn(r)
	if !ok || user == nil {
		h.err(w, http.StatusForbidden, "EFORBIDDEN", "owner only")
		return
	}
	pkg, err := h.st.GetPackage(r.Context(), strings.TrimPrefix(owner, "@"), h.registry, "", name)
	if err != nil {
		h.err(w, http.StatusNotFound, "ENOENT", "package not found")
		return
	}
	if !h.st.CanWritePackage(r.Context(), pkg, user.ID, user.IsAdmin) {
		h.err(w, http.StatusForbidden, "EFORBIDDEN", "package write access required")
		return
	}
	versions, _ := h.st.ListPackageVersions(r.Context(), pkg.ID)
	for _, v := range versions {
		_ = h.st.DeletePackageVersion(r.Context(), pkg.ID, v.Version)
	}
	writeJSON(w, http.StatusOK, map[string]any{"ok": true})
}

func (h *NpmHandler) handleLogin(w http.ResponseWriter, r *http.Request) {
	// npm login flow: client POSTs {name, password}. We use existing login.
	// Real implementation: validate password via auth.Service and mint a token.
	// For now we accept Bearer-pre-authenticated requests only.
	user, ok := h.authFn(r)
	if !ok || user == nil {
		h.err(w, http.StatusUnauthorized, "EUNAUTHORIZED", "use a registry token")
		return
	}
	writeJSON(w, http.StatusCreated, map[string]any{
		"token": "(use the token shown when you created it; not regenerable here)",
		"ok":    true,
	})
}

// ---------- helpers ----------

func tarballURL(r *http.Request, owner, name, version string) string {
	scheme := "http"
	if r.TLS != nil || r.Header.Get("X-Forwarded-Proto") == "https" {
		scheme = "https"
	}
	host := r.Host
	if v := r.Header.Get("X-Forwarded-Host"); v != "" {
		host = v
	}
	return fmt.Sprintf("%s://%s/api/registry/npm/%s/%s/-/%s-%s.tgz", scheme, host, owner, name, name, version)
}

func hexFromDigest(d string) string {
	if i := strings.Index(d, ":"); i > 0 {
		return d[i+1:]
	}
	return d
}

func (h *NpmHandler) err(w http.ResponseWriter, status int, code, msg string) {
	w.Header().Set("Content-Type", "application/json")
	if status == http.StatusUnauthorized {
		w.Header().Set("WWW-Authenticate", `Bearer realm="forged"`)
	}
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]any{"error": code, "reason": msg})
}
