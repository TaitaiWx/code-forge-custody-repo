-- Artifact bytes are published outside the metadata transaction. Keep enough
-- information to collect an interrupted upload even after its repository or
-- job is deleted.
CREATE TABLE ci_artifact_pending_objects (
    upload_id TEXT NOT NULL PRIMARY KEY,
    pipeline_id BIGINT NOT NULL,
    job_id BIGINT NOT NULL,
    storage_path TEXT NOT NULL UNIQUE,
    expires_at BIGINT NOT NULL,
    cleanup_after BIGINT NOT NULL,
    cleanup_lease_until BIGINT NOT NULL DEFAULT 0
);

CREATE INDEX idx_artifact_pending_cleanup
    ON ci_artifact_pending_objects (cleanup_after, upload_id);
