-- Published artifacts use immutable object keys. Record retired keys in
-- the metadata transaction so interrupted deletion can resume.
CREATE TABLE ci_artifact_deletions (
    id INTEGER PRIMARY KEY,
    pipeline_id INTEGER NOT NULL,
    job_id INTEGER NOT NULL,
    storage_path TEXT NOT NULL UNIQUE,
    next_attempt_at INTEGER NOT NULL DEFAULT 0
);
CREATE INDEX idx_ci_artifact_deletions_due ON ci_artifact_deletions(next_attempt_at, id);
