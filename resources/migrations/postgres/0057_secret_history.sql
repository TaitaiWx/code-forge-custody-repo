CREATE TABLE secret_history_scans (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    generation BIGINT NOT NULL DEFAULT 1,
    actor_id BIGINT REFERENCES users(id) ON DELETE SET NULL,
    status TEXT NOT NULL CHECK (status IN ('queued','running','complete','partial','failed','canceled')),
    total_objects BIGINT NOT NULL DEFAULT 0,
    checked_objects BIGINT NOT NULL DEFAULT 0,
    skipped_objects BIGINT NOT NULL DEFAULT 0,
    finding_count BIGINT NOT NULL DEFAULT 0,
    reason TEXT NOT NULL DEFAULT '',
    requested_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    snapshot_at TEXT NOT NULL DEFAULT '',
    finished_at TEXT NOT NULL DEFAULT '',
    cleanup_pending BIGINT NOT NULL DEFAULT 0 CHECK (cleanup_pending IN (0,1))
);
CREATE INDEX idx_secret_history_work ON secret_history_scans(updated_at, repo_id)
    WHERE status IN ('queued','running') OR cleanup_pending = 1;

CREATE TABLE secret_history_findings (
    repo_id BIGINT NOT NULL REFERENCES secret_history_scans(repo_id) ON DELETE CASCADE,
    generation BIGINT NOT NULL,
    object_id TEXT NOT NULL,
    rule TEXT NOT NULL,
    kind TEXT NOT NULL,
    line BIGINT NOT NULL,
    PRIMARY KEY(repo_id, generation, object_id)
);
