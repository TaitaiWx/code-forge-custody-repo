CREATE TABLE release_asset_deletions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    release_id BIGINT NOT NULL,
    storage_path TEXT NOT NULL,
    retry_at BIGINT NOT NULL DEFAULT 0
);

CREATE TRIGGER enqueue_release_asset_deletion AFTER DELETE ON release_assets
BEGIN
    INSERT INTO release_asset_deletions (release_id, storage_path)
    VALUES (OLD.release_id, OLD.storage_path);
END;
