package store

import (
	"context"
	"database/sql"
	"errors"
	"time"
)

type OCIBlobReference struct {
	Digest string
	Kind   string
}

const PackageUploadLifetime = 24 * time.Hour

func (s *Store) PublishPackageVersionBlob(ctx context.Context, version PackageVersion, mediaType string, refs []OCIBlobReference, install func() error) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	orgID, limit, before, err := s.packageStorageBeforeWrite(ctx, tx, version.PackageID)
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, upsertPackageBlobSQL, version.Digest, version.Size, mediaType, nowUTC()); err != nil {
		return err
	}
	ociScoped := 0
	if refs != nil {
		ociScoped = 1
	}
	id, err := insertID(ctx, tx, `INSERT INTO package_versions
		(package_id, version, digest, size, metadata, uploaded_by, uploaded_at, oci_scoped)
		VALUES (?, ?, ?, ?, ?, NULLIF(CAST(? AS BIGINT), 0), ?, ?)
		ON CONFLICT (package_id, version) DO UPDATE SET digest = excluded.digest, size = excluded.size,
		metadata = excluded.metadata, uploaded_by = excluded.uploaded_by, uploaded_at = excluded.uploaded_at,
		oci_scoped = excluded.oci_scoped`,
		version.PackageID, version.Version, version.Digest, version.Size, version.Metadata, version.UploadedBy, nowUTC(), ociScoped)
	if err != nil {
		return err
	}
	if _, err := tx.ExecContext(ctx, `DELETE FROM package_version_blobs WHERE version_id = ?`, id); err != nil {
		return err
	}
	for _, ref := range refs {
		if _, err := tx.ExecContext(ctx, `INSERT INTO package_version_blobs (version_id, digest, kind)
			VALUES (?, ?, ?)`, id, ref.Digest, ref.Kind); err != nil {
			return err
		}
	}
	return commitPackageBlob(ctx, tx, orgID, limit, before, install)
}

func (s *Store) packageStorageBeforeWrite(ctx context.Context, tx *sql.Tx, packageID int64) (orgID, limit, before int64, err error) {
	err = tx.QueryRowContext(ctx, `SELECT COALESCE(w.owner_id, 0)
		FROM packages p LEFT JOIN namespace_workspaces w ON w.kind = 'organization' AND w.namespace_id = p.org_id
		WHERE p.id = ? AND p.deleted_at = ''`, packageID).Scan(&orgID)
	if errors.Is(err, sql.ErrNoRows) {
		err = ErrNotFound
	}
	if err != nil || orgID == 0 {
		return
	}
	limit, err = s.lockOrganizationStorage(ctx, tx, orgID)
	if err != nil || limit == 0 {
		return
	}
	u, err := storageUsage(ctx, tx, orgWorkspaceID(orgID), 0, orgID)
	return orgID, limit, u.PackageBytes, err
}

func commitPackageBlob(ctx context.Context, tx *sql.Tx, orgID, limit, before int64, install func() error) error {
	if limit > 0 {
		u, err := storageUsage(ctx, tx, orgWorkspaceID(orgID), 0, orgID)
		if err != nil {
			return err
		}
		if u.PackageBytes > before && (u.UsedBytes > limit || u.ReservedBytes > limit-u.UsedBytes) {
			return ErrStorageQuotaExceeded
		}
	}
	if err := install(); err != nil {
		return err
	}
	return tx.Commit()
}

func (s *Store) ReadPackageOCIDigest(ctx context.Context, packageID int64, ref OCIBlobReference, uploadedSince time.Time) (bool, error) {
	query := `SELECT EXISTS (
		SELECT 1 FROM package_versions v JOIN package_version_blobs r ON r.version_id = v.id
		WHERE v.package_id = ? AND r.digest = ? AND r.kind = ?`
	args := []any{packageID, ref.Digest, ref.Kind}
	if ref.Kind == "manifest" {
		query += ` UNION ALL SELECT 1 FROM package_versions WHERE package_id = ? AND digest = ?`
		args = append(args, packageID, ref.Digest)
	} else {
		query += ` UNION ALL SELECT 1 FROM package_uploaded_blobs WHERE package_id = ? AND digest = ? AND uploaded_at > ?`
		args = append(args, packageID, ref.Digest, fixedUTC(uploadedSince))
	}
	var found bool
	err := s.db.QueryRowContext(ctx, query+` LIMIT 1)`, args...).Scan(&found)
	return found, err
}

// LegacyOCIManifests lets upgraded repositories read previously published
// layers before their manifests are republished with validated references.
func (s *Store) LegacyOCIManifests(ctx context.Context, packageID int64) ([]PackageVersion, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT DISTINCT digest, metadata FROM package_versions
		WHERE package_id = ? AND oci_scoped = 0 AND digest <> ''`, packageID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []PackageVersion
	for rows.Next() {
		var v PackageVersion
		if err := rows.Scan(&v.Digest, &v.Metadata); err != nil {
			return nil, err
		}
		out = append(out, v)
	}
	return out, rows.Err()
}

func (s *Store) RecordOCIBlob(ctx context.Context, packageID int64, digest string, size int64, install func() error) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	orgID, limit, before, err := s.packageStorageBeforeWrite(ctx, tx, packageID)
	if err != nil {
		return err
	}
	if err := recordOCIBlob(ctx, tx, packageID, digest, size); err != nil {
		return err
	}
	return commitPackageBlob(ctx, tx, orgID, limit, before, install)
}

func recordOCIBlob(ctx context.Context, tx *sql.Tx, packageID int64, digest string, size int64) error {
	stamp := nowUTC()
	if _, err := tx.ExecContext(ctx, upsertPackageBlobSQL, digest, size, "application/octet-stream", stamp); err != nil {
		return err
	}
	_, err := tx.ExecContext(ctx, `INSERT INTO package_uploaded_blobs (package_id, digest, uploaded_at)
		VALUES (?, ?, ?) ON CONFLICT (package_id, digest) DO UPDATE SET uploaded_at = excluded.uploaded_at`,
		packageID, digest, stamp)
	return err
}

func (s *Store) CompleteBlobUpload(ctx context.Context, uuid, digest string, size int64, install func() error) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	var packageID int64
	err = tx.QueryRowContext(ctx, `DELETE FROM package_uploads WHERE uuid = ? AND package_id IS NOT NULL RETURNING package_id`, uuid).Scan(&packageID)
	if errors.Is(err, sql.ErrNoRows) {
		return ErrNotFound
	}
	if err != nil {
		return err
	}
	orgID, limit, before, err := s.packageStorageBeforeWrite(ctx, tx, packageID)
	if err != nil {
		return err
	}
	if err := recordOCIBlob(ctx, tx, packageID, digest, size); err != nil {
		return err
	}
	return commitPackageBlob(ctx, tx, orgID, limit, before, install)
}

func (s *Store) DeleteExpiredOCIBlobs(ctx context.Context, before time.Time) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM package_uploaded_blobs WHERE uploaded_at <= ?`, fixedUTC(before))
	return err
}
