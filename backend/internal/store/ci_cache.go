package store

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"time"
)

// CIBlobCache is one row of the ci_cache table — a single cached tarball for
// a (repo, key, version_hash) triple.
type CIBlobCache struct {
	ID          int64
	RepoID      int64
	CacheKey    string
	VersionHash string
	BlobPath    string
	BlobSize    int64
	SHA256      string
	CreatedAt   time.Time
	LastUsedAt  time.Time
}

// CacheVersionHash computes the version namespace forged adds on top of a
// user-supplied cache key. Two workflows that pick the same `key:` but run
// on different OS / arch / language version must NOT collide.
//
// Inputs:
//   - os: "linux" | "darwin" | etc., from runs-on or the runner's labels
//   - arch: "amd64" | "arm64"
//   - extra: optional caller-controlled bytes (e.g. "go1.26" so a go upgrade
//     invalidates Go-module caches the way actions/setup-go does it).
//
// The hash is SHA-256(os | "|" | arch | "|" | extra). Stable across runs and
// across forged restarts.
func CacheVersionHash(os, arch, extra string) string {
	h := sha256.Sum256([]byte(os + "|" + arch + "|" + extra))
	return hex.EncodeToString(h[:])
}

// LookupCache returns the cache row for (repoID, key, versionHash) or nil if
// not present. Updates last_used_at on hit so the LRU eviction job can run
// off the LAST READ rather than the LAST WRITE.
func (s *Store) LookupCache(ctx context.Context, repoID int64, key, versionHash string) (*CIBlobCache, error) {
	row := s.readDB().QueryRowContext(ctx,
		`SELECT id, repo_id, cache_key, version_hash, blob_path, blob_size, sha256, created_at, last_used_at
		 FROM ci_cache WHERE repo_id = ? AND cache_key = ? AND version_hash = ?`,
		repoID, key, versionHash)
	c, err := scanCIBlobCache(row)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, nil
	}
	if err != nil {
		return nil, err
	}
	// Best-effort LRU bump. A failure here does not prevent the caller from
	// serving the cached blob — at worst the row evicts slightly earlier than
	// it would have.
	_, _ = s.db.ExecContext(ctx,
		`UPDATE ci_cache SET last_used_at = ? WHERE id = ?`,
		nowUTC(), c.ID)
	return c, nil
}

// CreateCache inserts (or replaces) the cache row. If the (repo_id, key,
// version_hash) tuple already exists, the old row is updated to point at the
// new blob — callers are expected to delete the old blob_path AFTER a
// successful create (the engine knows which to delete; the store doesn't
// touch the filesystem).
func (s *Store) CreateCache(ctx context.Context, c CIBlobCache) (*CIBlobCache, error) {
	if c.CacheKey == "" || c.VersionHash == "" || c.BlobPath == "" {
		return nil, fmt.Errorf("cache_key, version_hash, blob_path required")
	}
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO ci_cache (repo_id, cache_key, version_hash, blob_path, blob_size, sha256, created_at, last_used_at)
		 VALUES (?, ?, ?, ?, ?, ?, ?, ?)
		 ON CONFLICT (repo_id, cache_key, version_hash) DO UPDATE SET
		   blob_path    = excluded.blob_path,
		   blob_size    = excluded.blob_size,
		   sha256       = excluded.sha256,
		   last_used_at = excluded.last_used_at`,
		c.RepoID, c.CacheKey, c.VersionHash, c.BlobPath, c.BlobSize, c.SHA256, now, now)
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()
	c.ID = id
	c.CreatedAt = parseTime(now)
	c.LastUsedAt = c.CreatedAt
	return &c, nil
}

// ListCacheLRU returns the N least-recently-used cache rows for the repo. The
// caller decides which to evict.
func (s *Store) ListCacheLRU(ctx context.Context, repoID int64, limit int) ([]*CIBlobCache, error) {
	if limit <= 0 {
		limit = 100
	}
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, repo_id, cache_key, version_hash, blob_path, blob_size, sha256, created_at, last_used_at
		 FROM ci_cache WHERE repo_id = ? ORDER BY last_used_at ASC LIMIT ?`, repoID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*CIBlobCache
	for rows.Next() {
		c, err := scanCIBlobCache(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}

// DeleteCache removes the row by id. The caller is responsible for deleting
// the blob from disk after this returns nil.
func (s *Store) DeleteCache(ctx context.Context, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM ci_cache WHERE id = ?`, id)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// SumCacheBytes returns the total bytes stored across all cache rows for the
// repo. Used by the admin UI / quota enforcement.
func (s *Store) SumCacheBytes(ctx context.Context, repoID int64) (int64, error) {
	var n sql.NullInt64
	err := s.readDB().QueryRowContext(ctx,
		`SELECT SUM(blob_size) FROM ci_cache WHERE repo_id = ?`, repoID).Scan(&n)
	if err != nil {
		return 0, err
	}
	if !n.Valid {
		return 0, nil
	}
	return n.Int64, nil
}

func scanCIBlobCache(rs rowScanner) (*CIBlobCache, error) {
	var c CIBlobCache
	var created, lastUsed string
	err := rs.Scan(&c.ID, &c.RepoID, &c.CacheKey, &c.VersionHash, &c.BlobPath, &c.BlobSize, &c.SHA256, &created, &lastUsed)
	if err != nil {
		return nil, err
	}
	c.CreatedAt = parseTime(created)
	c.LastUsedAt = parseTime(lastUsed)
	return &c, nil
}
