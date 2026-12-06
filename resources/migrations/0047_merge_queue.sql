CREATE TABLE merge_queue_settings (
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    branch TEXT NOT NULL,
    workflow TEXT NOT NULL,
    PRIMARY KEY (repo_id, branch)
);

CREATE TABLE merge_queue_entries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    pr_id INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    queued_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    target_branch TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    base_sha TEXT NOT NULL DEFAULT '',
    candidate_sha TEXT NOT NULL DEFAULT '',
    workflow TEXT NOT NULL DEFAULT '',
    pipeline_id INTEGER REFERENCES pipelines(id) ON DELETE SET NULL,
    status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued','checking','merged','failed','canceled')),
    reason TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    checked_at TEXT NOT NULL DEFAULT '',
    started_at TEXT NOT NULL DEFAULT '',
    cleanup_pending INTEGER NOT NULL DEFAULT 0
);

CREATE UNIQUE INDEX idx_merge_queue_active_pr ON merge_queue_entries(pr_id) WHERE status IN ('queued','checking');
CREATE INDEX idx_merge_queue_active_branch ON merge_queue_entries(repo_id, target_branch, id) WHERE status IN ('queued','checking');
CREATE INDEX idx_merge_queue_check ON merge_queue_entries(checked_at, id) WHERE status IN ('queued','checking') OR cleanup_pending = 1;
CREATE INDEX idx_merge_queue_history ON merge_queue_entries(repo_id, target_branch, id DESC);
CREATE INDEX idx_merge_queue_pr ON merge_queue_entries(pr_id, id DESC);

ALTER TABLE pipelines ADD COLUMN workflow_sha TEXT NOT NULL DEFAULT '';
