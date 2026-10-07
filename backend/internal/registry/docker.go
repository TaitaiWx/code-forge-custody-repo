package registry

import (
	"context"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"strconv"
	"strings"

	"github.com/fengwenxuan/forged/internal/store"
)

// DockerHandler implements the Docker Registry HTTP API V2.
//
//	GET  /v2/                                     — version + auth ping
//	GET  /v2/_catalog                             — list packages
//	GET  /v2/<owner>/<name>/tags/list             — list tags
//	HEAD /v2/<owner>/<name>/manifests/<reference> — manifest existence
//	GET  /v2/<owner>/<name>/manifests/<reference> — fetch manifest
//	PUT  /v2/<owner>/<name>/manifests/<reference> — push manifest
//	HEAD /v2/<owner>/<name>/blobs/<digest>        — blob existence
//	GET  /v2/<owner>/<name>/blobs/<digest>        — fetch blob
//	POST /v2/<owner>/<name>/blobs/uploads/        — start upload
//	PATCH /v2/<owner>/<name>/blobs/uploads/<uuid> — append chunk
//	PUT   /v2/<owner>/<name>/blobs/uploads/<uuid>?digest=<sha> — finalize
//
// Authentication: Bearer token (registry token from settings) or Basic
// (user:password). Pull from public packages is anonymous.
type DockerHandler struct {
	bs       *BlobStore
	st       *store.Store
	authFn   func(r *http.Request) (*store.User, bool)
	registry string // "docker"
}

func NewDockerHandler(bs *BlobStore, st *store.Store, authFn func(r *http.Request) (*store.User, bool)) *DockerHandler {
	return &DockerHandler{bs: bs, st: st, authFn: authFn, registry: "docker"}
}

// ServeHTTP routes /v2/* paths.
func (h *DockerHandler) ServeHTTP(w http.ResponseWriter, r *http.Request) {
	w.Header().Set("Docker-Distribution-API-Version", "registry/2.0")
	path := strings.TrimPrefix(r.URL.Path, "/v2")
	path = strings.TrimPrefix(path, "/")

	// /v2/ ping
	if path == "" || path == "/" {
		// If the client supplies credentials, validate them so `docker login` succeeds.
		if r.Header.Get("Authorization") != "" {
			if _, ok := h.authFn(r); !ok {
				h.sendError(w, http.StatusUnauthorized, "UNAUTHORIZED", "bad credentials")
				return
			}
		}
		w.Header().Set("Content-Type", "application/json")
		w.WriteHeader(http.StatusOK)
		_, _ = w.Write([]byte(`{}`))
		return
	}

	if path == "_catalog" {
		h.handleCatalog(w, r)
		return
	}

	// Parse <owner>/<name>/(manifests|blobs|tags/list)/<rest>
	parts := strings.Split(path, "/")
	if len(parts) < 3 {
		h.sendError(w, http.StatusNotFound, "UNKNOWN", "unknown route")
		return
	}
	// Walk forward to find the verb segment ("manifests", "blobs", "tags").
	verbIdx := -1
	for i := 1; i < len(parts); i++ {
		if parts[i] == "manifests" || parts[i] == "blobs" || parts[i] == "tags" {
			verbIdx = i
			break
		}
	}
	if verbIdx < 1 {
		h.sendError(w, http.StatusNotFound, "UNKNOWN", "missing verb")
		return
	}
	owner := parts[0]
	name := strings.Join(parts[1:verbIdx], "/")
	verb := parts[verbIdx]
	rest := parts[verbIdx+1:]

	switch verb {
	case "tags":
		if len(rest) == 1 && rest[0] == "list" && r.Method == "GET" {
			h.handleTagsList(w, r, owner, name)
			return
		}
	case "manifests":
		if len(rest) != 1 {
			h.sendError(w, http.StatusBadRequest, "MANIFEST_INVALID", "bad reference")
			return
		}
		switch r.Method {
		case "HEAD", "GET":
			h.handleGetManifest(w, r, owner, name, rest[0], r.Method == "GET")
		case "PUT":
			h.handlePutManifest(w, r, owner, name, rest[0])
		case "DELETE":
			h.handleDeleteManifest(w, r, owner, name, rest[0])
		default:
			h.sendError(w, http.StatusMethodNotAllowed, "METHOD_NOT_ALLOWED", "")
		}
	case "blobs":
		if len(rest) >= 1 && rest[0] == "uploads" {
			h.handleUpload(w, r, owner, name, rest[1:])
			return
		}
		if len(rest) != 1 {
			h.sendError(w, http.StatusBadRequest, "BLOB_UNKNOWN", "bad blob ref")
			return
		}
		switch r.Method {
		case "HEAD", "GET":
			h.handleGetBlob(w, r, owner, name, rest[0], r.Method == "GET")
		default:
			h.sendError(w, http.StatusMethodNotAllowed, "METHOD_NOT_ALLOWED", "")
		}
	default:
		h.sendError(w, http.StatusNotFound, "UNKNOWN", "unknown verb")
	}
}

// ---------- handlers ----------

func (h *DockerHandler) handleCatalog(w http.ResponseWriter, r *http.Request) {
	user, _ := h.authFn(r)
	limit := 100
	if v := r.URL.Query().Get("n"); v != "" {
		if n, err := strconv.Atoi(v); err == nil && n > 0 && n < 1000 {
			limit = n
		}
	}
	// Naive: list packages where the viewer is the owner OR package is public.
	// For multi-owner catalogs we'd add a global "list all docker pkgs" query.
	var allRepos []string
	if user != nil {
		pkgs, _ := h.st.ListPackagesByOwner(r.Context(), user.Username)
		for _, p := range pkgs {
			if p.Registry == h.registry {
				allRepos = append(allRepos, p.OwnerLogin+"/"+p.Name)
			}
		}
	}
	if len(allRepos) > limit {
		allRepos = allRepos[:limit]
	}
	writeJSON(w, http.StatusOK, map[string]any{"repositories": allRepos})
}

func (h *DockerHandler) handleTagsList(w http.ResponseWriter, r *http.Request, owner, name string) {
	pkg, err := h.requirePkgRead(w, r, owner, name)
	if err != nil {
		return
	}
	versions, _ := h.st.ListPackageVersions(r.Context(), pkg.ID)
	tags := make([]string, 0, len(versions))
	for _, v := range versions {
		tags = append(tags, v.Version)
	}
	writeJSON(w, http.StatusOK, map[string]any{"name": owner + "/" + name, "tags": tags})
}

func (h *DockerHandler) handleGetManifest(w http.ResponseWriter, r *http.Request, owner, name, ref string, body bool) {
	pkg, err := h.requirePkgRead(w, r, owner, name)
	if err != nil {
		return
	}
	// ref is either a tag (lookup version → digest) or a digest (sha256:...)
	var digest string
	if strings.HasPrefix(ref, "sha256:") {
		digest = ref
	} else {
		v, err := h.st.GetPackageVersion(r.Context(), pkg.ID, ref)
		if err != nil {
			h.sendError(w, http.StatusNotFound, "MANIFEST_UNKNOWN", "tag not found")
			return
		}
		digest = v.Digest
	}
	rc, sz, err := h.bs.ReadBlob(digest)
	if err != nil {
		h.sendError(w, http.StatusNotFound, "MANIFEST_UNKNOWN", err.Error())
		return
	}
	defer rc.Close()
	w.Header().Set("Docker-Content-Digest", digest)
	w.Header().Set("Content-Type", "application/vnd.docker.distribution.manifest.v2+json")
	w.Header().Set("Content-Length", strconv.FormatInt(sz, 10))
	if !body {
		w.WriteHeader(http.StatusOK)
		return
	}
	w.WriteHeader(http.StatusOK)
	_, _ = io.Copy(w, rc)
}

func (h *DockerHandler) handlePutManifest(w http.ResponseWriter, r *http.Request, owner, name, ref string) {
	pkg, err := h.requirePkgWrite(w, r, owner, name)
	if err != nil {
		return
	}
	body, err := io.ReadAll(io.LimitReader(r.Body, 4<<20)) // 4 MiB cap
	if err != nil {
		h.sendError(w, http.StatusBadRequest, "MANIFEST_INVALID", err.Error())
		return
	}
	digest, size, err := h.bs.WriteBlob(strings.NewReader(string(body)))
	if err != nil {
		h.sendError(w, http.StatusInternalServerError, "INTERNAL", err.Error())
		return
	}
	_ = h.st.UpsertBlob(r.Context(), digest, size, "application/vnd.docker.distribution.manifest.v2+json")
	user, _ := h.authFn(r)
	var uid int64
	if user != nil {
		uid = user.ID
	}
	if _, err := h.st.UpsertPackageVersion(r.Context(), pkg.ID, ref, digest, string(body), size, uid); err != nil {
		h.sendError(w, http.StatusInternalServerError, "INTERNAL", err.Error())
		return
	}
	w.Header().Set("Docker-Content-Digest", digest)
	w.Header().Set("Location", fmt.Sprintf("/v2/%s/%s/manifests/%s", owner, name, ref))
	w.WriteHeader(http.StatusCreated)
}

func (h *DockerHandler) handleDeleteManifest(w http.ResponseWriter, r *http.Request, owner, name, ref string) {
	pkg, err := h.requirePkgWrite(w, r, owner, name)
	if err != nil {
		return
	}
	if !strings.HasPrefix(ref, "sha256:") {
		// Tag delete
		if err := h.st.DeletePackageVersion(r.Context(), pkg.ID, ref); err != nil {
			h.sendError(w, http.StatusNotFound, "MANIFEST_UNKNOWN", err.Error())
			return
		}
	}
	w.WriteHeader(http.StatusAccepted)
}

func (h *DockerHandler) handleGetBlob(w http.ResponseWriter, r *http.Request, owner, name, digest string, body bool) {
	if _, err := h.requirePkgRead(w, r, owner, name); err != nil {
		return
	}
	rc, sz, err := h.bs.ReadBlob(digest)
	if err != nil {
		h.sendError(w, http.StatusNotFound, "BLOB_UNKNOWN", err.Error())
		return
	}
	defer rc.Close()
	w.Header().Set("Docker-Content-Digest", digest)
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("Content-Length", strconv.FormatInt(sz, 10))
	if !body {
		w.WriteHeader(http.StatusOK)
		return
	}
	w.WriteHeader(http.StatusOK)
	_, _ = io.Copy(w, rc)
}

func (h *DockerHandler) handleUpload(w http.ResponseWriter, r *http.Request, owner, name string, rest []string) {
	pkg, err := h.requirePkgWrite(w, r, owner, name)
	if err != nil {
		return
	}
	user, _ := h.authFn(r)
	var uid int64
	if user != nil {
		uid = user.ID
	}
	// Start a new upload
	if r.Method == "POST" && len(rest) == 0 {
		// Monolithic upload via ?digest=...
		if dig := r.URL.Query().Get("digest"); dig != "" {
			gotDigest, sz, werr := h.bs.WriteBlob(r.Body)
			if werr != nil {
				h.sendError(w, http.StatusInternalServerError, "INTERNAL", werr.Error())
				return
			}
			if gotDigest != dig {
				h.sendError(w, http.StatusBadRequest, "DIGEST_INVALID", fmt.Sprintf("got %s expected %s", gotDigest, dig))
				return
			}
			_ = h.st.UpsertBlob(r.Context(), gotDigest, sz, "application/octet-stream")
			w.Header().Set("Docker-Content-Digest", gotDigest)
			w.Header().Set("Location", fmt.Sprintf("/v2/%s/%s/blobs/%s", owner, name, gotDigest))
			w.WriteHeader(http.StatusCreated)
			return
		}
		// Chunked upload session
		uuid, err := h.st.StartUpload(r.Context(), h.registry, uid)
		if err != nil {
			h.sendError(w, http.StatusInternalServerError, "INTERNAL", err.Error())
			return
		}
		w.Header().Set("Location", fmt.Sprintf("/v2/%s/%s/blobs/uploads/%s", owner, name, uuid))
		w.Header().Set("Docker-Upload-UUID", uuid)
		w.Header().Set("Range", "0-0")
		w.WriteHeader(http.StatusAccepted)
		return
	}

	if len(rest) != 1 {
		h.sendError(w, http.StatusBadRequest, "BLOB_UPLOAD_INVALID", "bad upload uuid")
		return
	}
	uuid := rest[0]
	switch r.Method {
	case "PATCH":
		total, err := h.bs.AppendChunk(uuid, r.Body)
		if err != nil {
			h.sendError(w, http.StatusInternalServerError, "BLOB_UPLOAD_INVALID", err.Error())
			return
		}
		_ = h.st.AppendUpload(r.Context(), uuid, total) // best-effort
		w.Header().Set("Location", fmt.Sprintf("/v2/%s/%s/blobs/uploads/%s", owner, name, uuid))
		w.Header().Set("Docker-Upload-UUID", uuid)
		w.Header().Set("Range", fmt.Sprintf("0-%d", total-1))
		w.WriteHeader(http.StatusAccepted)
	case "PUT":
		// Finalize. Optional final chunk in body.
		if r.ContentLength != 0 {
			if _, err := h.bs.AppendChunk(uuid, r.Body); err != nil {
				h.sendError(w, http.StatusInternalServerError, "BLOB_UPLOAD_INVALID", err.Error())
				return
			}
		}
		dig := r.URL.Query().Get("digest")
		if dig == "" {
			h.sendError(w, http.StatusBadRequest, "DIGEST_INVALID", "missing digest")
			return
		}
		gotDigest, sz, ferr := h.bs.FinalizeUpload(uuid, dig)
		if ferr != nil {
			h.sendError(w, http.StatusBadRequest, "DIGEST_INVALID", ferr.Error())
			return
		}
		_ = h.st.UpsertBlob(r.Context(), gotDigest, sz, "application/octet-stream")
		_ = h.st.FinishUpload(r.Context(), uuid)
		// Touch package.UpdatedAt
		_, _ = h.st.UpsertPackage(r.Context(), pkg.OwnerID, pkg.OwnerLogin, h.registry, pkg.Scope, pkg.Name)
		w.Header().Set("Docker-Content-Digest", gotDigest)
		w.Header().Set("Location", fmt.Sprintf("/v2/%s/%s/blobs/%s", owner, name, gotDigest))
		w.WriteHeader(http.StatusCreated)
	case "DELETE":
		h.bs.CancelUpload(uuid)
		_ = h.st.FinishUpload(r.Context(), uuid)
		w.WriteHeader(http.StatusNoContent)
	default:
		h.sendError(w, http.StatusMethodNotAllowed, "METHOD_NOT_ALLOWED", "")
	}
}

// ---------- helpers ----------

// requirePkgRead returns the package, creating an empty record on first read
// only if the requesting user is the owner (lazy registration). Public packages
// are readable by anonymous; private require write/owner.
func (h *DockerHandler) requirePkgRead(w http.ResponseWriter, r *http.Request, owner, name string) (*store.Package, error) {
	pkg, err := h.st.GetPackage(r.Context(), owner, h.registry, "", name)
	if errors.Is(err, store.ErrNotFound) {
		// Auto-create on first PUT (push) — for read this is just 404.
		// But many docker clients HEAD/GET first to check existence; if the
		// caller is the owner attempting to read, it's still a 404.
		h.sendError(w, http.StatusNotFound, "NAME_UNKNOWN", "package not found")
		return nil, err
	}
	if err != nil {
		h.sendError(w, http.StatusInternalServerError, "INTERNAL", err.Error())
		return nil, err
	}
	if pkg.Visibility == "private" {
		user, _ := h.authFn(r)
		if user == nil || (user.ID != pkg.OwnerID && !user.IsAdmin) {
			h.sendError(w, http.StatusUnauthorized, "UNAUTHORIZED", "auth required")
			return nil, errors.New("forbidden")
		}
	}
	return pkg, nil
}

func (h *DockerHandler) requirePkgWrite(w http.ResponseWriter, r *http.Request, owner, name string) (*store.Package, error) {
	user, ok := h.authFn(r)
	if !ok || user == nil {
		h.sendError(w, http.StatusUnauthorized, "UNAUTHORIZED", "auth required")
		return nil, errors.New("auth")
	}
	// For now: only the owner of the matching user (owner-name match) can push.
	if !strings.EqualFold(user.Username, owner) && !user.IsAdmin {
		h.sendError(w, http.StatusForbidden, "DENIED", "must be owner of namespace")
		return nil, errors.New("forbidden")
	}
	pkg, err := h.st.UpsertPackage(r.Context(), user.ID, owner, h.registry, "", name)
	if err != nil {
		h.sendError(w, http.StatusInternalServerError, "INTERNAL", err.Error())
		return nil, err
	}
	return pkg, nil
}

// sendError writes a Docker-Distribution v2 error response.
func (h *DockerHandler) sendError(w http.ResponseWriter, status int, code, msg string) {
	w.Header().Set("Content-Type", "application/json")
	if status == http.StatusUnauthorized {
		// Tells docker CLI to do `docker login` against this realm.
		w.Header().Set("WWW-Authenticate", `Basic realm="forged"`)
	}
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(map[string]any{
		"errors": []map[string]any{{"code": code, "message": msg}},
	})
}

func writeJSON(w http.ResponseWriter, status int, v any) {
	w.Header().Set("Content-Type", "application/json")
	w.WriteHeader(status)
	_ = json.NewEncoder(w).Encode(v)
}

var _ = context.TODO // keep import slot if we wire context-aware logging later
