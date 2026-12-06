package store

import (
	"context"
	"database/sql"
	"encoding/hex"
	"errors"
	"fmt"
	"path"
	"strconv"
	"time"
)

// LFSObject is one row of the lfs_objects table — content-addressed by oid
// (SHA-256 of the blob) and scoped per-repo.
type LFSObject struct {
	ID         int64
	RepoID     int64
	OID        string
	Size       int64
	BlobPath   string
	CreatedAt  time.Time
	LastUsedAt time.Time
}

// LFSObjectKey is a repository-scoped location shared by both storage modes.
func LFSObjectKey(repoID int64, oid string) (string, error) {
	if repoID <= 0 || len(oid) != 64 {
		return "", errors.New("invalid LFS object identity")
	}
	if _, err := hex.DecodeString(oid); err != nil {
		return "", errors.New("invalid LFS object identity")
	}
	return path.Join("lfs", strconv.FormatInt(repoID, 10), oid[:2], oid), nil
}

// LookupLFSObject finds a stored object by (repo, oid). Returns nil if not
// present.
func (s *Store) LookupLFSObject(ctx context.Context, repoID int64, oid string) (*LFSObject, error) {
	row := s.readDB().QueryRowContext(ctx,
		`SELECT id, repo_id, oid, size, blob_path, created_at, last_used_at
		 FROM lfs_objects WHERE repo_id = ? AND oid = ?`, repoID, oid)
	var o LFSObject
	var created, lastUsed string
	if err := row.Scan(&o.ID, &o.RepoID, &o.OID, &o.Size, &o.BlobPath, &created, &lastUsed); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, nil
		}
		return nil, err
	}
	o.CreatedAt = parseTime(created)
	o.LastUsedAt = parseTime(lastUsed)
	return &o, nil
}

// PutLFSObject records the metadata after a successful upload. Idempotent —
// re-puts of the same (repo, oid) update size + last_used.
func (s *Store) PutLFSObject(ctx context.Context, repoID int64, oid string, size int64, blobPath string) (*LFSObject, error) {
	if len(oid) != 64 {
		return nil, fmt.Errorf("lfs oid must be 64 hex chars, got %d", len(oid))
	}
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, err
	}
	defer tx.Rollback()
	storage, err := s.lockRepositoryStorage(ctx, tx, repoID)
	if err != nil {
		return nil, err
	}
	delta, err := lfsStorageGrowth(ctx, tx, repoID, oid, size)
	if err != nil {
		return nil, err
	}
	if err := consumeStorage(ctx, tx, storage, repoID, delta); err != nil {
		return nil, err
	}
	now := nowUTC()
	_, err = tx.ExecContext(ctx,
		`INSERT INTO lfs_objects (repo_id, oid, size, blob_path, created_at, last_used_at)
		 VALUES (?, ?, ?, ?, ?, ?)
		 ON CONFLICT (repo_id, oid) DO UPDATE SET
		   size = excluded.size,
		   blob_path = CASE
		       WHEN lfs_objects.blob_path LIKE 's3:%' AND excluded.blob_path NOT LIKE 's3:%' THEN lfs_objects.blob_path
		       ELSE excluded.blob_path END,
		   last_used_at = excluded.last_used_at`,
		repoID, oid, size, blobPath, now, now)
	if err != nil {
		return nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, err
	}
	return s.LookupLFSObject(ctx, repoID, oid)
}

func lfsStorageGrowth(ctx context.Context, q queryRower, repoID int64, oid string, size int64) (int64, error) {
	var current int64
	err := q.QueryRowContext(ctx, `SELECT size FROM lfs_objects WHERE repo_id = ? AND oid = ?`, repoID, oid).Scan(&current)
	if err != nil && !errors.Is(err, sql.ErrNoRows) {
		return 0, err
	}
	return size - current, nil
}

// TouchLFSObject bumps last_used_at after a successful download. Best-effort.
func (s *Store) TouchLFSObject(ctx context.Context, repoID int64, oid string) {
	_, _ = s.db.ExecContext(ctx,
		`UPDATE lfs_objects SET last_used_at = ? WHERE repo_id = ? AND oid = ?`,
		nowUTC(), repoID, oid)
}

// SumLFSBytes returns the total bytes stored for the repo. Used by admin/quota
// dashboards.
func (s *Store) SumLFSBytes(ctx context.Context, repoID int64) (int64, error) {
	var n sql.NullInt64
	err := s.readDB().QueryRowContext(ctx,
		`SELECT SUM(size) FROM lfs_objects WHERE repo_id = ?`, repoID).Scan(&n)
	if err != nil {
		return 0, err
	}
	if !n.Valid {
		return 0, nil
	}
	return n.Int64, nil
}
