CREATE TABLE release_asset_deletions (
    id BIGSERIAL PRIMARY KEY,
    release_id BIGINT NOT NULL,
    storage_path TEXT NOT NULL,
    retry_at BIGINT NOT NULL DEFAULT 0
);

CREATE FUNCTION enqueue_release_asset_deletion() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO release_asset_deletions (release_id, storage_path)
    VALUES (OLD.release_id, OLD.storage_path);
    RETURN OLD;
END;
$$;

CREATE TRIGGER enqueue_release_asset_deletion AFTER DELETE ON release_assets
FOR EACH ROW EXECUTE FUNCTION enqueue_release_asset_deletion();
