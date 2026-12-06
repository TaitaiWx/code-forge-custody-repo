package store

import "context"

type ObjectCollection string

const (
	LFSObjects    ObjectCollection = "LFS objects"
	CIArtifacts   ObjectCollection = "CI artifacts"
	ReleaseAssets ObjectCollection = "release assets"
)

// StoredObject identifies the payload for a durable record, including the
// previous location used for a compare-and-swap cutover after copying bytes.
type StoredObject struct {
	ID       int64
	Location string
	Size     int64
	Key      string
	LocalKey string
	SHA256   string
}

// ObjectsToMigrate returns one bounded page in ID order. Both backends use the
// same database rows and only a location prefix changes during cutover.
func (s *Store) ObjectsToMigrate(ctx context.Context, collection ObjectCollection, after int64, limit int) ([]StoredObject, error) {
	switch collection {
	case CIArtifacts:
		return s.artifactObjectsToMigrate(ctx, after, limit)
	case ReleaseAssets:
		return s.releaseAssetsToMigrate(ctx, after, limit)
	}
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, repo_id, oid, size, blob_path FROM lfs_objects WHERE id > ? ORDER BY id LIMIT ?`, after, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var page []StoredObject
	for rows.Next() {
		var obj StoredObject
		var repoID int64
		if err := rows.Scan(&obj.ID, &repoID, &obj.SHA256, &obj.Size, &obj.Location); err != nil {
			return nil, err
		}
		obj.Key, _ = LFSObjectKey(repoID, obj.SHA256)
		obj.LocalKey = obj.Key
		page = append(page, obj)
	}
	return page, rows.Err()
}

func (s *Store) artifactObjectsToMigrate(ctx context.Context, after int64, limit int) ([]StoredObject, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, pipeline_id, job_id, size_bytes, storage_path FROM ci_artifacts WHERE id > ? ORDER BY id LIMIT ?`, after, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var page []StoredObject
	for rows.Next() {
		var obj StoredObject
		var pipelineID, jobID int64
		if err := rows.Scan(&obj.ID, &pipelineID, &jobID, &obj.Size, &obj.Location); err != nil {
			return nil, err
		}
		obj.Key, _ = SharedArtifactKey(pipelineID, jobID, obj.Location)
		if obj.Key != "" {
			obj.LocalKey = obj.Key[len("artifacts/"):]
		}
		page = append(page, obj)
	}
	return page, rows.Err()
}

func (s *Store) releaseAssetsToMigrate(ctx context.Context, after int64, limit int) ([]StoredObject, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, release_id, size_bytes, storage_path FROM release_assets WHERE id > ? ORDER BY id LIMIT ?`, after, limit)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var page []StoredObject
	for rows.Next() {
		var obj StoredObject
		var releaseID int64
		if err := rows.Scan(&obj.ID, &releaseID, &obj.Size, &obj.Location); err != nil {
			return nil, err
		}
		if key, err := ReleaseAssetKey(releaseID, obj.Location); err == nil {
			obj.LocalKey = key
			obj.Key = ReleaseAssetObjectPrefix + key
		}
		page = append(page, obj)
	}
	return page, rows.Err()
}

func (s *Store) SetMigratedObjectLocation(ctx context.Context, collection ObjectCollection, obj StoredObject, newLocation string) (bool, error) {
	query := `UPDATE lfs_objects SET blob_path = ? WHERE id = ? AND blob_path = ? AND size = ?`
	switch collection {
	case CIArtifacts:
		query = `UPDATE ci_artifacts SET storage_path = ? WHERE id = ? AND storage_path = ? AND size_bytes = ?`
	case ReleaseAssets:
		query = `UPDATE release_assets SET storage_path = ? WHERE id = ? AND storage_path = ? AND size_bytes = ?`
	}
	result, err := s.db.ExecContext(ctx, query, newLocation, obj.ID, obj.Location, obj.Size)
	if err != nil {
		return false, err
	}
	count, err := result.RowsAffected()
	return count == 1, err
}
