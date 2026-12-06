CREATE TABLE ci_cache_blob_deletions (
    blob_path TEXT PRIMARY KEY,
    repo_id BIGINT NOT NULL,
    retry_at BIGINT NOT NULL DEFAULT 0
);

CREATE INDEX idx_ci_cache_blob_retry ON ci_cache_blob_deletions(retry_at, blob_path);
CREATE INDEX idx_ci_cache_blob_path ON ci_cache(blob_path);

CREATE TRIGGER enqueue_ci_cache_blob_delete AFTER DELETE ON ci_cache
BEGIN
    INSERT INTO ci_cache_blob_deletions (blob_path, repo_id) VALUES (OLD.blob_path, OLD.repo_id)
    ON CONFLICT (blob_path) DO NOTHING;
END;

CREATE TRIGGER enqueue_ci_cache_blob_replace AFTER UPDATE OF blob_path ON ci_cache
WHEN OLD.blob_path <> NEW.blob_path
BEGIN
    INSERT INTO ci_cache_blob_deletions (blob_path, repo_id) VALUES (OLD.blob_path, OLD.repo_id)
    ON CONFLICT (blob_path) DO NOTHING;
END;

-- Legacy cache keys could share one file. Its contents are ambiguous.
DELETE FROM ci_cache WHERE blob_path IN (
    SELECT blob_path FROM ci_cache GROUP BY blob_path HAVING COUNT(*) > 1
);
