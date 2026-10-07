package http

import (
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"net/http"
	"os"
	"path/filepath"
	"strings"

	"github.com/go-chi/chi/v5"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/http/httpx"
	"github.com/fengwenxuan/forged/internal/store"
)

// actions/cache-compatible blob store.
//
// API surface (intentionally minimal; designed to be drop-in for a
// forged-flavored fork of actions/cache):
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

const (
	maxCacheBlobBytes = 5 << 30 // 5 GiB per blob — actions/cache uses 10, but
	// forged's audience is 30-200 person teams; a single
	// 5 GiB tarball is plenty for go-modules / node_modules.
	cacheBlobSubdir = "ci-cache"
)

type cacheLookupReq struct {
	Key         string   `json:"key"`
	RestoreKeys []string `json:"restore_keys"`
	OS          string   `json:"os"`
	Arch        string   `json:"arch"`
	Extra       string   `json:"extra"`
}

// handleCacheLookup is the "do you have a cached blob for me?" probe. It
// matches exact key first, then walks restore_keys in order. Restore-key
// matches are returned with hit=true but a flag the caller can read to
// decide whether to refresh.
func (h *Handler) handleCacheLookup(w http.ResponseWriter, r *http.Request) {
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
	if req.OS == "" {
		req.OS = "any"
	}
	if req.Arch == "" {
		req.Arch = "any"
	}
	version := store.CacheVersionHash(req.OS, req.Arch, req.Extra)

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

// handleCacheUpload writes the body to disk and records the row.
func (h *Handler) handleCacheUpload(w http.ResponseWriter, r *http.Request) {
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
	osv := q.Get("os")
	if osv == "" {
		osv = "any"
	}
	arch := q.Get("arch")
	if arch == "" {
		arch = "any"
	}
	version := store.CacheVersionHash(osv, arch, q.Get("extra"))

	// Cap blob size before we touch disk.
	r.Body = http.MaxBytesReader(w, r.Body, maxCacheBlobBytes)

	dir := filepath.Join(h.DataDir, cacheBlobSubdir, fmt.Sprintf("%d", repo.ID))
	if err := os.MkdirAll(dir, 0o755); err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	// Use the version hash as the filename so different (os, arch) versions
	// of the same key live in separate files and can be evicted independently.
	filename := version + ".blob"
	path := filepath.Join(dir, filename)

	// Stream to a temp file, hash inline, then atomically rename. This way a
	// half-uploaded blob never replaces a valid one on disk.
	tmp := path + ".tmp"
	f, err := os.Create(tmp)
	if err != nil {
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	hasher := sha256.New()
	mw := io.MultiWriter(f, hasher)
	n, err := io.Copy(mw, r.Body)
	if cerr := f.Close(); err == nil {
		err = cerr
	}
	if err != nil {
		_ = os.Remove(tmp)
		// MaxBytesReader returns an error with `*MaxBytesError`; surface a
		// clean 413 in that case.
		var maxErr *http.MaxBytesError
		if errors.As(err, &maxErr) {
			httpx.WriteError(w, http.StatusRequestEntityTooLarge,
				fmt.Sprintf("cache blob exceeded %d bytes", maxCacheBlobBytes))
			return
		}
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	if err := os.Rename(tmp, path); err != nil {
		_ = os.Remove(tmp)
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}

	relPath := filepath.Join(cacheBlobSubdir, fmt.Sprintf("%d", repo.ID), filename)
	row, err := h.Store.CreateCache(r.Context(), store.CIBlobCache{
		RepoID:      repo.ID,
		CacheKey:    key,
		VersionHash: version,
		BlobPath:    relPath,
		BlobSize:    n,
		SHA256:      hex.EncodeToString(hasher.Sum(nil)),
	})
	if err != nil {
		_ = os.Remove(path)
		httpx.WriteError(w, http.StatusInternalServerError, err.Error())
		return
	}
	httpx.WriteJSON(w, http.StatusCreated, map[string]any{
		"id":     row.ID,
		"size":   row.BlobSize,
		"sha256": row.SHA256,
	})
}

// handleCacheDownload streams the blob back. No auth — the row id is
// effectively a per-repo capability, and only repo readers can have learned
// it via /lookup. (This mirrors how actions/cache's download URLs are
// time-limited capability URLs.)
//
// Future: time-sign the URL via a server secret so leaked IDs don't grant
// indefinite access. Phase 2.
func (h *Handler) handleCacheDownload(w http.ResponseWriter, r *http.Request) {
	idStr := chi.URLParam(r, "id")
	var id int64
	_, err := fmt.Sscanf(idStr, "%d", &id)
	if err != nil || id <= 0 {
		httpx.WriteError(w, http.StatusBadRequest, "invalid id")
		return
	}
	// We don't have a GetCacheByID — fetch via list is wasteful. Inline a
	// small read against the writer DB (it's a hot read).
	var (
		path   string
		size   int64
		digest string
	)
	row := h.Store.DB().QueryRowContext(r.Context(),
		`SELECT blob_path, blob_size, sha256 FROM ci_cache WHERE id = ?`, id)
	if err := row.Scan(&path, &size, &digest); err != nil {
		httpx.WriteError(w, http.StatusNotFound, "cache not found")
		return
	}
	full := filepath.Join(h.DataDir, path)
	f, err := os.Open(full)
	if err != nil {
		httpx.WriteError(w, http.StatusNotFound, "cache blob missing on disk")
		return
	}
	defer f.Close()

	w.Header().Set("Content-Type", "application/octet-stream")
	w.Header().Set("X-Cache-Sha256", digest)
	w.Header().Set("Content-Length", fmt.Sprintf("%d", size))
	if _, err := io.Copy(w, f); err != nil {
		// Client disconnect mid-stream — nothing we can do; the response
		// header was already sent.
		return
	}
}

func cacheHitDTO(c *store.CIBlobCache, restored bool) map[string]any {
	return map[string]any{
		"hit":          true,
		"restore_hit":  restored,
		"id":           c.ID,
		"size":         c.BlobSize,
		"sha256":       c.SHA256,
		"download_url": fmt.Sprintf("/api/ci/cache/download/%d", c.ID),
	}
}
