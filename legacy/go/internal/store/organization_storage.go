package store

import (
	"context"
	"crypto/rand"
	"database/sql"
	"errors"
	"strconv"
	"time"
)

var (
	ErrStorageQuotaExceeded      = errors.New("storage quota exceeded")
	ErrStorageReservationExpired = errors.New("upload reservation expired; retry the upload")
	ErrInvalidStorageQuota       = errors.New("quota_bytes must be a nonnegative integer up to 9007199254740991")
	ErrStorageTransferBusy       = errors.New("finish active uploads before transferring the repository")
)

const maxOrganizationStorageQuota = 1<<53 - 1
const storageReservationTTL = 30 * time.Minute

type StorageUsage struct {
	QuotaBytes    int64 `json:"quota_bytes"`
	UsedBytes     int64 `json:"used_bytes"`
	GitBytes      int64 `json:"git_bytes"`
	LFSBytes      int64 `json:"lfs_bytes"`
	ReleaseBytes  int64 `json:"release_bytes"`
	ArtifactBytes int64 `json:"artifact_bytes"`
	CacheBytes    int64 `json:"cache_bytes"`
	PackageBytes  int64 `json:"package_bytes"`
	ReservedBytes int64 `json:"reserved_bytes"`
}

func (s *Store) checkStorageTransfer(ctx context.Context, tx *sql.Tx, repoID int64, current, next, kind string, ownerID int64) error {
	var busy bool
	if err := tx.QueryRowContext(ctx, `SELECT EXISTS (
		SELECT 1 FROM storage_upload_reservations WHERE repo_id = ? AND expires_at > ?)`, repoID, time.Now().UnixMilli()).Scan(&busy); err != nil {
		return err
	}
	if busy {
		return ErrStorageTransferBusy
	}
	if kind != "organization" {
		return nil
	}
	limit, err := s.lockOrganizationStorage(ctx, tx, ownerID)
	if err != nil || limit == 0 {
		return err
	}
	project, err := storageUsage(ctx, tx, current, repoID, 0)
	if err != nil {
		return err
	}
	return checkStorageGrowth(ctx, tx, repositoryStorage{workspaceID: next, orgID: ownerID, limit: limit}, project.UsedBytes)
}

// Totals are based on the current metadata, so local and object-storage modes
// agree. A trashed repository continues to occupy its workspace's capacity.
func storageUsage(ctx context.Context, q queryRower, workspace string, repoID, orgID int64) (StorageUsage, error) {
	return storageUsageAt(ctx, q, workspace, repoID, orgID, time.Now())
}

func (u *StorageUsage) sumBytes() {
	u.UsedBytes = u.GitBytes + u.LFSBytes + u.ReleaseBytes + u.ArtifactBytes + u.CacheBytes + u.PackageBytes
}

func storageUsageAt(ctx context.Context, q queryRower, workspace string, repoID, orgID int64, now time.Time) (StorageUsage, error) {
	const query = `WITH scope_repos AS (
		SELECT r.id, r.size_bytes FROM repos r
		JOIN repository_workspaces w ON w.repo_id = r.id
		WHERE w.workspace_id = ? AND (CAST(? AS BIGINT) = 0 OR r.id = ?)
	), scope_packages AS (
		SELECT p.id FROM packages p JOIN namespace_workspaces w
			ON w.kind = 'organization' AND w.namespace_id = p.org_id
		WHERE w.workspace_id = ? AND CAST(? AS BIGINT) = 0
	), package_digests AS (
		SELECT v.digest FROM package_versions v JOIN scope_packages p ON p.id = v.package_id
		UNION
		SELECT b.digest FROM package_version_blobs b JOIN package_versions v ON v.id = b.version_id
			JOIN scope_packages p ON p.id = v.package_id
		UNION
		SELECT u.digest FROM package_uploaded_blobs u JOIN scope_packages p ON p.id = u.package_id
		WHERE u.uploaded_at > ?
	)
	SELECT COALESCE((SELECT SUM(size_bytes) FROM scope_repos), 0),
	       COALESCE((SELECT SUM(l.size) FROM lfs_objects l JOIN scope_repos r ON r.id = l.repo_id), 0),
	       COALESCE((SELECT SUM(a.size_bytes) FROM release_assets a JOIN releases v ON v.id = a.release_id
	                 JOIN scope_repos r ON r.id = v.repo_id), 0),
	       COALESCE((SELECT SUM(a.size_bytes) FROM ci_artifacts a JOIN pipelines p ON p.id = a.pipeline_id
	                 JOIN scope_repos r ON r.id = p.repo_id), 0),
	       COALESCE((SELECT SUM(c.blob_size) FROM ci_cache c JOIN scope_repos r ON r.id = c.repo_id), 0),
	       COALESCE((SELECT SUM(b.size) FROM package_digests d JOIN package_blobs b ON b.digest = d.digest), 0),
	       COALESCE((SELECT SUM(size_bytes) FROM storage_upload_reservations
	                 WHERE org_id = ? AND expires_at > ? AND (CAST(? AS BIGINT) = 0 OR repo_id = ?)), 0)`
	var u StorageUsage
	err := q.QueryRowContext(ctx, query, workspace, repoID, repoID, workspace, repoID,
		fixedUTC(now.Add(-PackageUploadLifetime)), orgID, now.UnixMilli(), repoID, repoID).
		Scan(&u.GitBytes, &u.LFSBytes, &u.ReleaseBytes, &u.ArtifactBytes, &u.CacheBytes, &u.PackageBytes, &u.ReservedBytes)
	u.sumBytes()
	return u, err
}

func orgWorkspaceID(id int64) string { return "org:" + strconv.FormatInt(id, 10) }

func (s *Store) GetOrgStorageUsage(ctx context.Context, orgID int64) (StorageUsage, error) {
	var limit int64
	err := s.db.QueryRowContext(ctx, `SELECT storage_quota_bytes FROM orgs WHERE id = ? AND parent_id IS NULL`, orgID).Scan(&limit)
	if errors.Is(err, sql.ErrNoRows) {
		return StorageUsage{}, ErrNotFound
	}
	if err != nil {
		return StorageUsage{}, err
	}
	u, err := storageUsage(ctx, s.db, orgWorkspaceID(orgID), 0, orgID)
	u.QuotaBytes = limit
	return u, err
}

func (s *Store) SetOrgStorageQuota(ctx context.Context, orgID, quota int64) error {
	if quota < 0 || quota > maxOrganizationStorageQuota {
		return ErrInvalidStorageQuota
	}
	res, err := s.db.ExecContext(ctx, `UPDATE orgs SET storage_quota_bytes = ? WHERE id = ? AND parent_id IS NULL`, quota, orgID)
	if err != nil {
		return err
	}
	if n, err := res.RowsAffected(); err != nil {
		return err
	} else if n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) lockOrganizationStorage(ctx context.Context, tx *sql.Tx, orgID int64) (int64, error) {
	query := `SELECT storage_quota_bytes FROM orgs WHERE id = ? AND parent_id IS NULL`
	if s.isPostgres() {
		query += " FOR UPDATE"
	}
	var limit int64
	err := tx.QueryRowContext(ctx, query, orgID).Scan(&limit)
	return limit, err
}

func fitsStorageQuota(u StorageUsage, limit, delta int64) bool {
	if limit == 0 || delta <= 0 {
		return true
	}
	return u.UsedBytes <= limit && u.ReservedBytes <= limit-u.UsedBytes && delta <= limit-u.UsedBytes-u.ReservedBytes
}

type repositoryStorage struct {
	workspaceID string
	orgID       int64
	limit       int64
	gitBytes    int64
}

func getRepositoryStorage(ctx context.Context, q queryRower, repoID int64) (repositoryStorage, error) {
	var r repositoryStorage
	err := q.QueryRowContext(ctx, `SELECT w.workspace_id, COALESCE(o.id, 0),
	       COALESCE(o.storage_quota_bytes, u.quota_bytes), r.size_bytes
	FROM repos r JOIN repository_workspaces w ON w.repo_id = r.id
	JOIN users u ON u.id = r.owner_id
	LEFT JOIN orgs o ON w.kind = 'organization' AND o.id = w.owner_id
	WHERE r.id = ? AND r.deleted_at = ''`, repoID).Scan(&r.workspaceID, &r.orgID, &r.limit, &r.gitBytes)
	if errors.Is(err, sql.ErrNoRows) {
		return r, ErrNotFound
	}
	return r, err
}

func (s *Store) lockRepositoryStorage(ctx context.Context, tx *sql.Tx, repoID int64) (repositoryStorage, error) {
	if err := s.lockRepository(ctx, tx, repoID); err != nil {
		return repositoryStorage{}, err
	}
	r, err := getRepositoryStorage(ctx, tx, repoID)
	if err == nil && r.orgID != 0 {
		r.limit, err = s.lockOrganizationStorage(ctx, tx, r.orgID)
	}
	return r, err
}

func checkStorageGrowth(ctx context.Context, tx *sql.Tx, r repositoryStorage, delta int64) error {
	if r.limit == 0 || delta <= 0 {
		return nil
	}
	u, err := storageUsage(ctx, tx, r.workspaceID, 0, r.orgID)
	if err != nil {
		return err
	}
	if !fitsStorageQuota(u, r.limit, delta) {
		return ErrStorageQuotaExceeded
	}
	return nil
}

type storageReservationContextKey struct{}

// ReserveStorage checks the actual staged size before publishing the payload.
// The resulting context carries a capability used only inside Forge. Passing
// it to the metadata insert consumes the reservation in that same transaction.
func (s *Store) ReserveStorage(ctx context.Context, repoID, size int64, lfsOID string) (context.Context, func(), error) {
	var growth func(*sql.Tx) (int64, error)
	if lfsOID != "" {
		growth = func(tx *sql.Tx) (int64, error) { return lfsStorageGrowth(ctx, tx, repoID, lfsOID, size) }
	}
	return s.reserveStorage(ctx, repoID, size, growth)
}

func (s *Store) reserveStorage(ctx context.Context, repoID, size int64, growth func(*sql.Tx) (int64, error)) (context.Context, func(), error) {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return nil, nil, err
	}
	defer tx.Rollback()
	r, err := s.lockRepositoryStorage(ctx, tx, repoID)
	if err != nil {
		return nil, nil, err
	}
	if r.orgID == 0 {
		return ctx, func() {}, nil
	}
	if growth != nil {
		size, err = growth(tx)
		if err != nil {
			return nil, nil, err
		}
	}
	if err := checkStorageGrowth(ctx, tx, r, size); err != nil {
		return nil, nil, err
	}
	id := rand.Text()
	if _, err := tx.ExecContext(ctx, `INSERT INTO storage_upload_reservations (id, repo_id, org_id, size_bytes, expires_at)
		VALUES (?, ?, ?, ?, ?)`, id, repoID, r.orgID, max(0, size), time.Now().Add(storageReservationTTL).UnixMilli()); err != nil {
		return nil, nil, err
	}
	if err := tx.Commit(); err != nil {
		return nil, nil, err
	}
	return context.WithValue(ctx, storageReservationContextKey{}, id), func() {
		cleanup, cancel := context.WithTimeout(context.WithoutCancel(ctx), 5*time.Second)
		defer cancel()
		_, _ = s.db.ExecContext(cleanup, `DELETE FROM storage_upload_reservations WHERE id = ?`, id)
	}, nil
}

func consumeStorage(ctx context.Context, tx *sql.Tx, r repositoryStorage, repoID, delta int64) error {
	if id, ok := ctx.Value(storageReservationContextKey{}).(string); ok {
		var size int64
		err := tx.QueryRowContext(ctx, `DELETE FROM storage_upload_reservations
			WHERE id = ? AND repo_id = ? AND org_id = ? AND expires_at > ? RETURNING size_bytes`,
			id, repoID, r.orgID, time.Now().UnixMilli()).Scan(&size)
		if errors.Is(err, sql.ErrNoRows) || (err == nil && size < delta) {
			return ErrStorageReservationExpired
		}
		return err
	}
	if r.orgID == 0 {
		return nil
	}
	return checkStorageGrowth(ctx, tx, r, delta)
}

func (s *Store) ExpireStorageReservations(ctx context.Context) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM storage_upload_reservations WHERE expires_at <= ?`, time.Now().UnixMilli())
	return err
}

func (s *Store) GitStorageLimited(ctx context.Context, repoID int64) (bool, error) {
	r, err := getRepositoryStorage(ctx, s.db, repoID)
	return r.limit > 0, err
}

// CheckGitStorage records the admitted size, including any Git quarantine
// pack, so concurrent uploads and pushes see the capacity already reserved.
func (s *Store) CheckGitStorage(ctx context.Context, repoID, size int64) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if err := s.lockAccountLifecycleShared(ctx, tx); err != nil {
		return err
	}
	r, err := s.lockRepositoryStorage(ctx, tx, repoID)
	if err != nil {
		return err
	}
	if r.orgID != 0 {
		if r.limit > 0 {
			usage, err := storageUsage(ctx, tx, r.workspaceID, 0, r.orgID)
			if err != nil {
				return err
			}
			usage.UsedBytes -= r.gitBytes
			if !fitsStorageQuota(usage, r.limit, size) {
				return ErrStorageQuotaExceeded
			}
		}
	} else {
		// Preserve the personal Git quota separately from organization totals.
		// On PostgreSQL the owner's row serializes writes to multiple repos.
		query := `SELECT u.quota_bytes FROM users u JOIN repos r ON r.owner_id = u.id WHERE r.id = ?`
		if s.isPostgres() {
			query += " FOR UPDATE OF u"
		}
		if err := tx.QueryRowContext(ctx, query, repoID).Scan(&r.limit); err != nil {
			return err
		}
		if r.limit > 0 {
			var used int64
			if err := tx.QueryRowContext(ctx, `SELECT COALESCE(SUM(r.size_bytes), 0) FROM repos r
				WHERE r.owner_id = (SELECT owner_id FROM repos WHERE id = ?) AND r.org_id IS NULL AND r.deleted_at = ''`, repoID).Scan(&used); err != nil {
				return err
			}
			if !fitsStorageQuota(StorageUsage{UsedBytes: used - r.gitBytes}, r.limit, size) {
				return ErrStorageQuotaExceeded
			}
		}
	}
	if _, err := tx.ExecContext(ctx, `UPDATE repos SET size_bytes = ? WHERE id = ?`, size, repoID); err != nil {
		return err
	}
	return tx.Commit()
}

// UpdateRepoSizeIfUnchanged keeps a slow disk walk from replacing an admission
// measurement committed while the background worker was walking the directory.
func (s *Store) UpdateRepoSizeIfUnchanged(ctx context.Context, repoID, oldSize, size int64) error {
	_, err := s.db.ExecContext(ctx, `UPDATE repos SET size_bytes = ? WHERE id = ? AND size_bytes = ?`, size, repoID, oldSize)
	return err
}
