package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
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
	now := nowUTC()
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO lfs_objects (repo_id, oid, size, blob_path, created_at, last_used_at)
		 VALUES (?, ?, ?, ?, ?, ?)
		 ON CONFLICT (repo_id, oid) DO UPDATE SET
		   size = excluded.size,
		   blob_path = excluded.blob_path,
		   last_used_at = excluded.last_used_at`,
		repoID, oid, size, blobPath, now, now)
	if err != nil {
		return nil, err
	}
	return s.LookupLFSObject(ctx, repoID, oid)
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
