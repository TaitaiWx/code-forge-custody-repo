-- Migration 0025: Git LFS (Large File Storage) — required for any repo with
-- binaries, ML models, design assets, fonts.
--
-- Storage model: content-addressed by SHA-256 ("oid" in LFS parlance) per
-- repo. On disk at <data_dir>/lfs/<repo_id>/<oid[:2]>/<oid>. The row tracks
-- (size, created_at) so we can serve the LFS Batch API responses without a
-- statfs.

CREATE TABLE IF NOT EXISTS lfs_objects (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    -- The LFS object id — always sha256(content). 64 hex chars.
    oid         TEXT    NOT NULL,
    size        INTEGER NOT NULL,
    -- Path relative to data_dir/lfs/<repo_id>. Format: <oid[:2]>/<oid>.
    -- Stored so we don't need to recompute the shard layout on every fetch.
    blob_path   TEXT    NOT NULL,
    created_at  TEXT    NOT NULL,
    -- Tracks when the object was last fetched. Used by future garbage-
    -- collection: objects with no recent fetch + no referencing commit
    -- can be pruned.
    last_used_at TEXT   NOT NULL,
    UNIQUE (repo_id, oid)
);
CREATE INDEX IF NOT EXISTS idx_lfs_objects_repo ON lfs_objects(repo_id);
CREATE INDEX IF NOT EXISTS idx_lfs_objects_lru  ON lfs_objects(last_used_at);
