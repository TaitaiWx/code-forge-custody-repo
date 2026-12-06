CREATE TABLE repo_push_mirrors (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    url TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    credential TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    prune_deleted INTEGER NOT NULL DEFAULT 0,
    overwrite_diverged INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    last_error TEXT NOT NULL DEFAULT '',
    last_started_at TEXT NOT NULL DEFAULT '',
    last_success_at TEXT NOT NULL DEFAULT '',
    due_at_ms INTEGER NOT NULL DEFAULT 0,
    requested_generation INTEGER NOT NULL DEFAULT 1,
    completed_generation INTEGER NOT NULL DEFAULT 0,
    failures INTEGER NOT NULL DEFAULT 0,
    last_push_event TEXT NOT NULL DEFAULT '',
    synced_refs TEXT NOT NULL DEFAULT '{}',
    UNIQUE (repo_id, url)
);
CREATE INDEX idx_repo_push_mirror_due ON repo_push_mirrors(enabled, due_at_ms, id);
