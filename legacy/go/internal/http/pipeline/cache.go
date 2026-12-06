package pipeline

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"net/http"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/objectstore"
	"github.com/fengwenxuan/forged/internal/store"
)

// Repository cache blob API for user credentials. Workflow actions use the
// separate job-scoped API in workflow_cache.go.
//
//   POST /api/repos/{owner}/{name}/ci/cache/lookup
//     body: {key, restore_keys?, os, arch, extra?}
//     resp: 200 {hit: true,  cache: {id, size, sha256, download_url}}
//           200 {hit: false}
//
//   POST /api/repos/{owner}/{name}/ci/cache/upload
//     body: raw bytes (tar.zst preferred)
//     query: ?key=...&os=...&arch=...&extra=...
//     resp: 201 {id, size, sha256}
//
//   GET  /api/ci/cache/download/{id}
//     resp: stream of bytes (with sha256 from creation in X-Cache-Sha256)

const maxCacheBlobBytes = 5 << 30 // 5 GiB per blob.

type cacheLookupReq struct {
	Key         string   `json:"key"`
	RestoreKeys []string `json:"restore_keys"`
	OS          string   `json:"os"`
	Arch        string   `json:"arch"`
	Extra       string   `json:"extra"`
}

// CacheLookup is the "do you have a cached blob for me?" probe. It
// matches exact key first, then walks restore_keys in order. Restore-key
// matches are returned with hit=true but a flag the caller can read to
// decide whether to refresh.
func (h *Handler) CacheLookup(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "read access required")
		return
	}
	var req cacheLookupReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		httpx.WriteError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if strings.TrimSpace(req.Key) == "" {
		httpx.WriteError(w, http.StatusBadRequest, "key required")
		return
	}
	version := cacheVersion(req.OS, req.Arch, req.Extra)

	// Exact match.
	if c, err := h.Store.LookupCache(r.Context(), repo.ID, req.Key, version); err == nil && c != nil {
		httpx.WriteJSON(w, http.StatusOK, cacheHitDTO(c, false))
		return
	}

	// Restore-key fallback: a workflow may say
	//   key: v3-go-${{ hashFiles('go.sum') }}
	//   restore_keys:
	//     - v3-go-
	// We don't implement the full GitHub semantics (prefix match) here — for
	// Phase 1 we treat restore_keys as additional exact keys, matching what
	// the simpler implementations do.
	for _, rk := range req.RestoreKeys {
		if strings.TrimSpace(rk) == "" {
			continue
		}
		if c, err := h.Store.LookupCache(r.Context(), repo.ID, rk, version); err == nil && c != nil {
			httpx.WriteJSON(w, http.StatusOK, cacheHitDTO(c, true))
			return
		}
	}
	httpx.WriteJSON(w, http.StatusOK, map[string]any{"hit": false})
}

// CacheUpload publishes a unique payload and then replaces the cache entry.
func (h *Handler) CacheUpload(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.LoadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.Store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "write access required")
		return
	}

	q := r.URL.Query()
	key := strings.TrimSpace(q.Get("key"))
	if key == "" {
		httpx.WriteError(w, http.StatusBadRequest, "?key= required")
		return
	}
	h.publishCacheBlob(w, r, store.CIBlobCache{
		RepoID: repo.ID, CacheKey: key, VersionHash: cacheVersion(q.Get("os"), q.Get("arch"), q.Get("extra")),
	}, maxCacheBlobBytes)
}

func (h *Handler) publishCacheBlob(w http.ResponseWriter, r *http.Request, entry store.CIBlobCache, byteLimit int64) {
	ctx, cancel := context.WithTimeout(r.Context(), 30*time.Minute)
	defer cancel()
	cacheDir := fmt.Sprintf("%s/%d", store.CacheBlobDirectory, entry.RepoID)
	dir := ""
	if h.ObjectStorage == nil {
		dir = filepath.Join(h.DataDir, filepath.FromSlash(cacheDir))
		if err := os.MkdirAll(dir, 0o755); err != nil {
			writeCacheUploadError(w, err)
			return
		}
	}
	f, err := os.CreateTemp(dir, "cache-*.blob")
	if err != nil {
		writeCacheUploadError(w, err)
		return
	}
	preserveLocal := false
	defer func() {
		_ = f.Close()
		if !preserveLocal {
			_ = os.Remove(f.Name())
		}
	}()
	objectKey := cacheDir + "/" + filepath.Base(f.Name())
	location := objectKey
	if h.ObjectStorage != nil {
		location = objectstore.RemotePrefix + objectKey
	}
	if err := h.Store.StageCacheBlob(ctx, entry.RepoID, location); err != nil {
		writeCacheUploadError(w, err)
		return
	}

	hasher := sha256.New()
	n, err := io.Copy(io.MultiWriter(f, hasher), http.MaxBytesReader(w, r.Body, byteLimit))
	if err != nil {
		var maxErr *http.MaxBytesError
		if errors.As(err, &maxErr) {
			httpx.WriteError(w, http.StatusRequestEntityTooLarge, fmt.Sprintf("cache blob exceeded %d bytes", byteLimit))
			return
		}
		writeCacheUploadError(w, err)
		return
	}
	entry.BlobPath = location
	entry.BlobSize = n
	entry.SHA256 = hex.EncodeToString(hasher.Sum(nil))
	reserved, release, err := h.Store.ReserveCacheStorage(ctx, entry)
	if err != nil {
		writeCacheUploadError(w, err)
		return
	}
	defer release()

	if h.ObjectStorage != nil {
		if _, err := f.Seek(0, io.SeekStart); err != nil {
			writeCacheUploadError(w, err)
			return
		}
		if err := h.ObjectStorage.Put(ctx, objectKey, f, n); err != nil {
			writeCacheUploadError(w, err)
			return
		}
	} else {
		if err := f.Sync(); err != nil {
			writeCacheUploadError(w, err)
			return
		}
		if err := f.Close(); err != nil {
			writeCacheUploadError(w, err)
			return
		}
		// If the commit result is uncertain, the cleanup record decides
		// whether the filesystem payload is still needed.
		preserveLocal = true
	}
	var job *store.Job
	if entry.RefScope != "" {
		var ok bool
		if job, ok = h.ciJobInState(w, r, "success"); !ok {
			return
		}
	}
	row, err := h.Store.CreateCache(reserved, entry)
	if err != nil {
		writeCacheUploadError(w, err)
		return
	}
	if job != nil {
		_ = h.Store.AppendJobLogAutoSeq(ctx, job.ID, "system", "Workflow cache saved")
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"id":     row.ID,
		"size":   row.BlobSize,
		"sha256": row.SHA256,
	})
}

func cacheVersion(osName, arch, extra string) string {
	if osName == "" {
		osName = "any"
	}
	if arch == "" {
		arch = "any"
	}
	return store.CacheVersionHash(osName, arch, extra)
}

func writeCacheUploadError(w http.ResponseWriter, err error) {
	if errors.Is(err, store.ErrWorkflowCacheExists) {
		httpx.WriteError(w, http.StatusConflict, err.Error())
		return
	}
	if !httpx.WriteStorageError(w, err) {
		slog.Warn("save CI cache", "err", err)
		httpx.WriteError(w, http.StatusInternalServerError, "could not save CI cache")
	}
}

// CacheDownload checks the current repository permissions before serving a cache.
func (h *Handler) CacheDownload(w http.ResponseWriter, r *http.Request) {
	id, err := strconv.ParseInt(chi.URLParam(r, "id"), 10, 64)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	ctx := r.Context()
	user := auth.FromContext(ctx)
	if user == nil {
		httpx.WriteError(w, http.StatusUnauthorized, "authentication required")
		return
	}
	row, err := h.Store.GetCacheByID(ctx, id)
	if err != nil || row.RefScope != "" {
		httpx.WriteError(w, http.StatusNotFound, "cache not found")
		return
	}
	repo, err := h.Store.GetRepoByID(ctx, row.RepoID)
	if err != nil || h.Store.IsRepoDeleted(ctx, row.RepoID) {
		httpx.WriteError(w, http.StatusNotFound, "repository not found")
		return
	}
	if !h.Store.CanRead(ctx, repo, user.ID, user.IsAdmin) {
		httpx.WriteError(w, http.StatusForbidden, "read access required")
		return
	}
	h.streamCacheBlob(w, r, row)
}

func (h *Handler) streamCacheBlob(w http.ResponseWriter, r *http.Request, row *store.CIBlobCache) {
	ctx := r.Context()
	key, err := store.CacheBlobKey(row.RepoID, row.BlobPath)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "cache blob unavailable")
		return
	}
	f, size, err := objectstore.Open(ctx, h.ObjectStorage, row.BlobPath, key, h.DataDir, key)
	if err != nil {
		if errors.Is(err, os.ErrNotExist) {
			httpx.WriteError(w, http.StatusNotFound, "cache blob missing")
		} else {
			httpx.WriteError(w, http.StatusServiceUnavailable, "cache storage unavailable")
		}
		return
	}
	defer f.Close()
	if size != row.BlobSize {
		httpx.WriteError(w, http.StatusNotFound, "cache blob size mismatch")
		return
	}
	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("X-Cache-Sha256", row.SHA256)
	w.Header().Set("Content-Length", strconv.FormatInt(size, 10))
	if _, err := io.Copy(w, f); err == nil {
		h.Store.TouchCache(ctx, row.ID)
	}
}

func cacheHitDTO(c *store.CIBlobCache, restored bool) map[string]any {
	path := "/api/ci/cache/download/"
	if c.RefScope != "" {
		path = "/api/ci/workflow-cache/"
	}
	return map[string]any{
		"hit":          true,
		"restore_hit":  restored,
		"id":           c.ID,
		"size":         c.BlobSize,
		"sha256":       c.SHA256,
		"download_url": path + strconv.FormatInt(c.ID, 10),
	}
}
