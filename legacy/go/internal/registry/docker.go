package registry

import (
	"bytes"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"os"
	"strconv"
	"strings"
	"time"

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
		if !h.allowOCIDigest(w, r, pkg.ID, ref, "manifest", "MANIFEST_UNKNOWN") {
			return
		}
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
	body, err := io.ReadAll(io.LimitReader(r.Body, maxManifestSize+1))
	if err != nil {
		h.sendError(w, http.StatusBadRequest, "MANIFEST_INVALID", err.Error())
		return
	}
	if len(body) > maxManifestSize {
		h.sendError(w, http.StatusRequestEntityTooLarge, "MANIFEST_INVALID", "manifest exceeds size limit")
		return
	}
	manifest, err := parseManifest(body)
	if err != nil {
		h.sendError(w, http.StatusBadRequest, "MANIFEST_INVALID", err.Error())
		return
	}
	user, _ := h.authFn(r)
	var uid int64
	if user != nil {
		uid = user.ID
	}
	ctx := r.Context()
	expected := ""
	if strings.HasPrefix(ref, "sha256:") {
		expected = ref
	}
	digest, _, err := h.bs.writePackageBlob(ctx, bytes.NewReader(body), expected, func(digest string, size int64, install func() error) error {
		refs, err := h.bs.manifestReferencesForPublish(ctx, pkg.ID, manifest)
		if err != nil {
			return err
		}
		version := store.PackageVersion{PackageID: pkg.ID, Version: ref, Digest: digest, Size: size, Metadata: string(body), UploadedBy: uid}
		return h.st.PublishPackageVersionBlob(ctx, version, "application/vnd.docker.distribution.manifest.v2+json", refs, install)
	})
	switch {
	case errors.Is(err, errMissingBlob):
		h.sendError(w, http.StatusBadRequest, "MANIFEST_BLOB_UNKNOWN", err.Error())
		return
	case errors.Is(err, errInvalidManifest), errors.Is(err, errDigestMismatch):
		h.sendError(w, http.StatusBadRequest, "MANIFEST_INVALID", err.Error())
		return
	case errors.Is(err, store.ErrStorageQuotaExceeded):
		h.sendError(w, http.StatusInsufficientStorage, "DENIED", err.Error())
		return
	case err != nil:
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
	pkg, err := h.requirePkgRead(w, r, owner, name)
	if err != nil || !h.allowOCIDigest(w, r, pkg.ID, digest, "blob", "BLOB_UNKNOWN") {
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

func (h *DockerHandler) allowOCIDigest(w http.ResponseWriter, r *http.Request, packageID int64, digest, kind, code string) bool {
	found, err := h.bs.canReadOCIObject(r.Context(), packageID, store.OCIBlobReference{Digest: digest, Kind: kind})
	if err != nil {
		slog.Warn("resolve OCI package object", "err", err)
		h.sendError(w, http.StatusInternalServerError, "INTERNAL", "package objects unavailable")
		return false
	}
	if !found {
		h.sendError(w, http.StatusNotFound, code, "object not found in package")
	}
	return found
}

func (h *DockerHandler) handleUpload(w http.ResponseWriter, r *http.Request, owner, name string, rest []string) {
	if len(rest) == 1 && rest[0] == "" {
		rest = nil
	}
	pkg, err := h.requirePkgWrite(w, r, owner, name)
	if err != nil {
		return
	}
	user, _ := h.authFn(r)
	var uid int64
	if user != nil {
		uid = user.ID
	}
	if r.Method == "POST" && len(rest) == 0 {
		h.startBlobUpload(w, r, pkg, uid)
		return
	}
	if len(rest) != 1 || !validUploadID(rest[0]) {
		h.sendError(w, http.StatusNotFound, "BLOB_UPLOAD_UNKNOWN", "upload session not found")
		return
	}
	h.handleUploadSession(w, r, pkg, uid, rest[0])
}

func (h *DockerHandler) startBlobUpload(w http.ResponseWriter, r *http.Request, pkg *store.Package, uid int64) {
	if expected := r.URL.Query().Get("digest"); expected != "" {
		digest, _, err := h.bs.writePackageBlob(r.Context(), r.Body, expected, func(digest string, size int64, install func() error) error {
			return h.st.RecordOCIBlob(r.Context(), pkg.ID, digest, size, install)
		})
		if err != nil {
			h.sendUploadError(w, err)
			return
		}
		writeBlobCreated(w, pkg, digest)
		return
	}
	uuid, err := h.st.StartUpload(r.Context(), h.registry, uid, pkg.ID)
	if err != nil {
		h.sendUploadError(w, err)
		return
	}
	writeUploadStatus(w, pkg, uuid, 0, http.StatusAccepted)
}

func (h *DockerHandler) handleUploadSession(w http.ResponseWriter, r *http.Request, pkg *store.Package, uid int64, uuid string) {
	ctx := r.Context()
	cutoff := time.Now().Add(-uploadLifetime)
	if err := h.st.CheckUpload(ctx, uuid, h.registry, uid, pkg.ID, cutoff); err != nil {
		h.sendUploadError(w, err)
		return
	}
	f, err := h.bs.lockUpload(uuid, true)
	if err != nil {
		h.sendUploadError(w, err)
		return
	}
	defer f.Close()
	if err := h.st.BindUpload(ctx, uuid, h.registry, uid, pkg.ID, cutoff); err != nil {
		h.sendUploadError(w, err)
		return
	}
	switch r.Method {
	case http.MethodGet:
		info, err := f.Stat()
		if err != nil {
			h.sendUploadError(w, err)
			return
		}
		writeUploadStatus(w, pkg, uuid, info.Size(), http.StatusNoContent)
	case "PATCH":
		total, err := appendUploadChunk(f, r.Body, r.Header.Get("Content-Range"))
		if err == nil {
			err = h.st.SetUploadSize(ctx, uuid, total)
		}
		if err != nil {
			w.Header().Set("Range", uploadRange(total))
			h.sendUploadError(w, err)
			return
		}
		writeUploadStatus(w, pkg, uuid, total, http.StatusAccepted)
	case "PUT":
		h.finishBlobUpload(w, r, pkg, uuid, f)
	case "DELETE":
		if err := h.st.FinishUpload(ctx, uuid); err != nil {
			h.sendUploadError(w, err)
			return
		}
		_ = os.Remove(f.Name())
		w.WriteHeader(http.StatusNoContent)
	default:
		h.sendError(w, http.StatusMethodNotAllowed, "METHOD_NOT_ALLOWED", "")
	}
}

func (h *DockerHandler) finishBlobUpload(w http.ResponseWriter, r *http.Request, pkg *store.Package, uuid string, f *os.File) {
	expected := r.URL.Query().Get("digest")
	if _, err := h.bs.blobPath(expected); err != nil {
		h.sendError(w, http.StatusBadRequest, "DIGEST_INVALID", "expected a SHA-256 digest")
		return
	}
	before, err := f.Stat()
	if err != nil {
		h.sendUploadError(w, err)
		return
	}
	if r.ContentLength != 0 {
		if _, err := appendUploadChunk(f, r.Body, r.Header.Get("Content-Range")); err != nil {
			w.Header().Set("Range", uploadRange(before.Size()))
			h.sendUploadError(w, err)
			return
		}
	}
	if _, err := f.Seek(0, io.SeekStart); err != nil {
		h.sendUploadError(w, err)
		return
	}
	digest, _, err := h.bs.writePackageBlob(r.Context(), f, expected, func(digest string, size int64, install func() error) error {
		return h.st.CompleteBlobUpload(r.Context(), uuid, digest, size, install)
	})
	if (errors.Is(err, errDigestMismatch) || errors.Is(err, store.ErrStorageQuotaExceeded)) && r.ContentLength != 0 {
		err = errors.Join(err, f.Truncate(before.Size()))
	}
	if err != nil {
		h.sendUploadError(w, err)
		return
	}
	_ = os.Remove(f.Name())
	writeBlobCreated(w, pkg, digest)
}

func writeUploadStatus(w http.ResponseWriter, pkg *store.Package, uuid string, size int64, status int) {
	w.Header().Set("Location", fmt.Sprintf("/v2/%s/%s/blobs/uploads/%s", pkg.OwnerLogin, pkg.Name, uuid))
	w.Header().Set("Docker-Upload-UUID", uuid)
	w.Header().Set("Range", uploadRange(size))
	w.WriteHeader(status)
}

func writeBlobCreated(w http.ResponseWriter, pkg *store.Package, digest string) {
	w.Header().Set("Docker-Content-Digest", digest)
	w.Header().Set("Location", fmt.Sprintf("/v2/%s/%s/blobs/%s", pkg.OwnerLogin, pkg.Name, digest))
	w.WriteHeader(http.StatusCreated)
}

func (h *DockerHandler) sendUploadError(w http.ResponseWriter, err error) {
	switch {
	case errors.Is(err, store.ErrNotFound):
		h.sendError(w, http.StatusNotFound, "BLOB_UPLOAD_UNKNOWN", "upload session not found")
	case errors.Is(err, errUploadRange):
		h.sendError(w, http.StatusRequestedRangeNotSatisfiable, "BLOB_UPLOAD_INVALID", err.Error())
	case errors.Is(err, errDigestMismatch):
		h.sendError(w, http.StatusBadRequest, "DIGEST_INVALID", err.Error())
	case errors.Is(err, store.ErrStorageQuotaExceeded):
		h.sendError(w, http.StatusInsufficientStorage, "DENIED", err.Error())
	case errors.Is(err, errUploadBusy):
		w.Header().Set("Retry-After", "1")
		h.sendError(w, http.StatusServiceUnavailable, "BLOB_UPLOAD_INVALID", err.Error())
	default:
		slog.Warn("registry upload failed", "err", err)
		h.sendError(w, http.StatusInternalServerError, "INTERNAL", "upload could not be saved")
	}
}

// ---------- helpers ----------

// requirePkgRead enforces the package's current namespace permissions.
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
		if user == nil || !h.st.CanReadPackage(r.Context(), pkg, user.ID, user.IsAdmin) {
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
	pkg, err := h.st.PublishPackage(r.Context(), user, owner, h.registry, "", name)
	if errors.Is(err, store.ErrNotFound) || errors.Is(err, store.ErrPackagePermission) {
		h.sendError(w, http.StatusForbidden, "DENIED", "package write access required")
		return nil, err
	}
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
