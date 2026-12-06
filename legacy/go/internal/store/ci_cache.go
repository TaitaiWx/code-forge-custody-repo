package store

import (
	"context"
	"crypto/sha256"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"path"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/objectstore"
)

// CIBlobCache is one row of the ci_cache table — a single cached tarball for
// a (repo, key, version_hash) triple.
type CIBlobCache struct {
	ID          int64
	RepoID      int64
	CacheKey    string
	VersionHash string
	RefScope    string
	BlobPath    string
	BlobSize    int64
	SHA256      string
	CreatedAt   time.Time
	LastUsedAt  time.Time
}

const CacheBlobDirectory = "ci-cache"

const cacheColumns = "id, repo_id, cache_key, version_hash, ref_scope, blob_path, blob_size, sha256, created_at, last_used_at"

var ErrWorkflowCacheExists = errors.New("workflow cache already exists for this key")

func CacheBlobKey(repoID int64, location string) (string, error) {
	key, _ := strings.CutPrefix(location, objectstore.RemotePrefix)
	dir := fmt.Sprintf("%s/%d", CacheBlobDirectory, repoID)
	if path.Dir(key) != dir || key != path.Clean(key) || !strings.HasSuffix(key, ".blob") {
		return "", errors.New("invalid CI cache location")
	}
	return key, nil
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
	return s.lookupScopedCache(ctx, repoID, "", key, versionHash)
}

// LookupWorkflowCache resolves an exact key or the most recent literal prefix
// match within one repository, ref, and archive version.
func (s *Store) LookupWorkflowCache(ctx context.Context, repoID int64, scope, key, versionHash string, prefix bool) (*CIBlobCache, error) {
	if !prefix {
		return s.lookupScopedCache(ctx, repoID, scope, key, versionHash)
	}
	row := s.db.QueryRowContext(ctx,
		`SELECT `+cacheColumns+` FROM ci_cache
		 WHERE repo_id = ? AND ref_scope = ? AND version_hash = ?
		   AND substr(cache_key, 1, length(CAST(? AS TEXT))) = ?
		 ORDER BY created_at DESC, id DESC LIMIT 1`, repoID, scope, versionHash, key, key)
	return s.scanCacheHit(ctx, row)
}

func (s *Store) lookupScopedCache(ctx context.Context, repoID int64, scope, key, versionHash string) (*CIBlobCache, error) {
	row := s.db.QueryRowContext(ctx,
		`SELECT `+cacheColumns+` FROM ci_cache WHERE repo_id = ? AND cache_key = ? AND version_hash = ? AND ref_scope = ?`,
		repoID, key, versionHash, scope)
	return s.scanCacheHit(ctx, row)
}

func (s *Store) scanCacheHit(ctx context.Context, row *sql.Row) (*CIBlobCache, error) {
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
	s.TouchCache(ctx, c.ID)
	return c, nil
}

func (s *Store) GetCacheByID(ctx context.Context, id int64) (*CIBlobCache, error) {
	c, err := scanCIBlobCache(s.db.QueryRowContext(ctx,
		`SELECT `+cacheColumns+` FROM ci_cache WHERE id = ?`, id))
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	return c, err
}

func (s *Store) TouchCache(ctx context.Context, id int64) {
	now := nowUTC()
	_, _ = s.db.ExecContext(ctx, `UPDATE ci_cache SET last_used_at = ? WHERE id = ? AND last_used_at < ?`, now, id, now)
}

func cacheStorageGrowth(ctx context.Context, tx *sql.Tx, c CIBlobCache) (int64, error) {
	var previous int64
	err := tx.QueryRowContext(ctx, `SELECT blob_size FROM ci_cache
		WHERE repo_id = ? AND cache_key = ? AND version_hash = ?`, c.RepoID, c.CacheKey, c.VersionHash).Scan(&previous)
	if errors.Is(err, sql.ErrNoRows) {
		err = nil
	}
	return c.BlobSize - previous, err
}

func (s *Store) ReserveCacheStorage(ctx context.Context, c CIBlobCache) (context.Context, func(), error) {
	return s.reserveStorage(ctx, c.RepoID, c.BlobSize, func(tx *sql.Tx) (int64, error) {
		return cacheStorageGrowth(ctx, tx, c)
	})
}

// CreateCache publishes the cache metadata and removes the staging record
// atomically. The database queues any replaced blob for deletion.
func (s *Store) CreateCache(ctx context.Context, c CIBlobCache) (*CIBlobCache, error) {
	if c.CacheKey == "" || c.VersionHash == "" || c.BlobPath == "" || c.BlobSize < 0 {
		return nil, errors.New("cache_key, version_hash, blob_path and nonnegative blob_size required")
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback()
	r, err := s.lockRepositoryStorage(ctx, tx, c.RepoID)
	if err != nil {
		return nil, err
	}
	if c.RefScope != "" {
		var id int64
		err := tx.QueryRowContext(ctx, `SELECT id FROM ci_cache WHERE repo_id = ? AND cache_key = ? AND version_hash = ?`,
			c.RepoID, c.CacheKey, c.VersionHash).Scan(&id)
		if err == nil {
			return nil, ErrWorkflowCacheExists
		}
		if !errors.Is(err, sql.ErrNoRows) {
			return nil, err
		}
	}
	delta, err := cacheStorageGrowth(ctx, tx, c)
	if err != nil {
		return nil, err
	}
	if err := consumeStorage(ctx, tx, r, c.RepoID, delta); err != nil {
		return nil, err
	}
	now := nowUTC()
	id, err := insertID(ctx, tx,
		`INSERT INTO ci_cache (repo_id, cache_key, version_hash, ref_scope, blob_path, blob_size, sha256, created_at, last_used_at)
		 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
		 ON CONFLICT (repo_id, cache_key, version_hash) DO UPDATE SET
		   blob_path    = excluded.blob_path,
		   blob_size    = excluded.blob_size,
		   sha256       = excluded.sha256,
		   last_used_at = excluded.last_used_at`,
		c.RepoID, c.CacheKey, c.VersionHash, c.RefScope, c.BlobPath, c.BlobSize, c.SHA256, now, now)
	if err != nil {
		return nil, err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM ci_cache_blob_deletions WHERE blob_path = ?`, c.BlobPath); err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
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
		`SELECT `+cacheColumns+` FROM ci_cache WHERE repo_id = ? ORDER BY last_used_at ASC LIMIT ?`, repoID, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*CIBlobCache{}
	for rows.Next() {
		c, err := scanCIBlobCache(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, c)
	}
	return out, rows.Err()
}

// DeleteCache removes the row and queues the blob for deletion.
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

type CacheBlobDeletion struct {
	Location string
	RepoID   int64
}

// StageCacheBlob schedules cleanup even if publication is interrupted.
func (s *Store) StageCacheBlob(ctx context.Context, repoID int64, location string) error {
	_, err := s.db.ExecContext(ctx, `INSERT INTO ci_cache_blob_deletions (blob_path, repo_id, retry_at) VALUES (?, ?, ?)`,
		location, repoID, time.Now().Add(time.Hour).UnixMilli())
	return err
}

func (s *Store) PruneExpiredCaches(ctx context.Context, cutoff time.Time) error {
	stamp := fixedUTC(cutoff)
	_, err := s.db.ExecContext(ctx, `DELETE FROM ci_cache WHERE id IN (
		SELECT id FROM ci_cache WHERE last_used_at < ? ORDER BY last_used_at, id LIMIT 500
	) AND last_used_at < ?`, stamp, stamp)
	return err
}

func (s *Store) DueCacheBlobDeletions(ctx context.Context, now time.Time) ([]CacheBlobDeletion, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT blob_path, repo_id FROM ci_cache_blob_deletions
		WHERE retry_at <= ? ORDER BY retry_at, blob_path LIMIT 500`, now.UnixMilli())
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var pending []CacheBlobDeletion
	for rows.Next() {
		var d CacheBlobDeletion
		if err := rows.Scan(&d.Location, &d.RepoID); err != nil {
			return nil, err
		}
		pending = append(pending, d)
	}
	return pending, rows.Err()
}

func (s *Store) CacheBlobInUse(ctx context.Context, location string) (bool, error) {
	var used bool
	err := s.db.QueryRowContext(ctx, `SELECT EXISTS (SELECT 1 FROM ci_cache WHERE blob_path = ?)`, location).Scan(&used)
	return used, err
}

func (s *Store) FinishCacheBlobDeletion(ctx context.Context, location string) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM ci_cache_blob_deletions WHERE blob_path = ?`, location)
	return err
}

func (s *Store) RetryCacheBlobDeletion(ctx context.Context, location string, next time.Time) error {
	_, err := s.db.ExecContext(ctx, `UPDATE ci_cache_blob_deletions SET retry_at = ? WHERE blob_path = ?`, next.UnixMilli(), location)
	return err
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
	err := rs.Scan(&c.ID, &c.RepoID, &c.CacheKey, &c.VersionHash, &c.RefScope, &c.BlobPath, &c.BlobSize, &c.SHA256, &created, &lastUsed)
	if err != nil {
		return nil, err
	}
	c.CreatedAt = parseTime(created)
	c.LastUsedAt = parseTime(lastUsed)
	return &c, nil
}
