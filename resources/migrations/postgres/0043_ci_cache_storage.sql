CREATE TABLE ci_cache_blob_deletions (
    blob_path TEXT PRIMARY KEY,
    repo_id BIGINT NOT NULL,
    retry_at BIGINT NOT NULL DEFAULT 0
);

CREATE INDEX idx_ci_cache_blob_retry ON ci_cache_blob_deletions(retry_at, blob_path);
CREATE INDEX idx_ci_cache_blob_path ON ci_cache(blob_path);

CREATE FUNCTION enqueue_ci_cache_blob_deletion() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF OLD.blob_path = NEW.blob_path THEN
            RETURN NEW;
        END IF;
    END IF;
    INSERT INTO ci_cache_blob_deletions (blob_path, repo_id) VALUES (OLD.blob_path, OLD.repo_id)
    ON CONFLICT (blob_path) DO NOTHING;
    RETURN OLD;
END;
$$;

CREATE TRIGGER enqueue_ci_cache_blob_deletion AFTER DELETE OR UPDATE OF blob_path ON ci_cache
FOR EACH ROW EXECUTE FUNCTION enqueue_ci_cache_blob_deletion();

-- Legacy cache keys could share one file. Its contents are ambiguous.
DELETE FROM ci_cache WHERE blob_path IN (
    SELECT blob_path FROM ci_cache GROUP BY blob_path HAVING COUNT(*) > 1
);
