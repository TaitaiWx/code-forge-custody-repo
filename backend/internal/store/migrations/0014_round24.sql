-- Round 24: storage durability — soft delete, scrub history, quotas, multi-target backup.

-- ---------- Soft delete ----------
--
-- Add a deleted_at sentinel to the things users can "delete" from the UI.
-- A non-null deleted_at = in the trash, hidden from normal queries, recoverable
-- for FORGED_TRASH_RETAIN_DAYS (default 30) before a background job hard-deletes.

ALTER TABLE repos    ADD COLUMN deleted_at TEXT NOT NULL DEFAULT '';
ALTER TABLE users    ADD COLUMN deleted_at TEXT NOT NULL DEFAULT '';
ALTER TABLE packages ADD COLUMN deleted_at TEXT NOT NULL DEFAULT '';

CREATE INDEX IF NOT EXISTS idx_repos_deleted    ON repos(deleted_at);
CREATE INDEX IF NOT EXISTS idx_users_deleted    ON users(deleted_at);
CREATE INDEX IF NOT EXISTS idx_packages_deleted ON packages(deleted_at);

-- ---------- Storage quotas ----------

ALTER TABLE repos ADD COLUMN size_bytes INTEGER NOT NULL DEFAULT 0;
ALTER TABLE users ADD COLUMN quota_bytes INTEGER NOT NULL DEFAULT 0;  -- 0 = no per-user cap
ALTER TABLE repos ADD COLUMN quota_bytes INTEGER NOT NULL DEFAULT 0;  -- 0 = use user quota

-- ---------- Background job history ----------
--
-- Append-only log of every scrub / backup / GC run so the admin page can show
-- "last successful run" and any failures. Trimmed by the same background job.

CREATE TABLE IF NOT EXISTS storage_jobs (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind         TEXT    NOT NULL,           -- 'scrub' | 'orphan_gc' | 'log_prune' | 'artifact_prune' | 'backup' | 'trash_purge' | 'fsck'
    started_at   TEXT    NOT NULL,
    finished_at  TEXT    NOT NULL DEFAULT '',
    status       TEXT    NOT NULL DEFAULT 'running',  -- 'running' | 'ok' | 'failed'
    items_seen   INTEGER NOT NULL DEFAULT 0,
    items_acted  INTEGER NOT NULL DEFAULT 0,
    notes        TEXT    NOT NULL DEFAULT ''           -- error message or summary
);
CREATE INDEX IF NOT EXISTS idx_storage_jobs_kind ON storage_jobs(kind, started_at DESC);

-- ---------- Per-repo health flags ----------
--
-- Set by post-push `git fsck` and by the scrubber when integrity issues found.
-- Surfaced on the admin Storage page; admin can clear after fixing.

CREATE TABLE IF NOT EXISTS repo_health (
    repo_id      INTEGER PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    last_fsck_at TEXT    NOT NULL DEFAULT '',
    last_fsck_ok INTEGER NOT NULL DEFAULT 1,
    last_fsck_msg TEXT   NOT NULL DEFAULT '',
    last_scrub_at TEXT   NOT NULL DEFAULT '',
    needs_attention INTEGER NOT NULL DEFAULT 0
);

-- ---------- Backup mirror state ----------
--
-- Each row = one backup-target sync attempt. Lets the admin see "S3 mirror is
-- 3 days behind" or "rsync failed last 5 times".

CREATE TABLE IF NOT EXISTS backup_mirror_runs (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    target       TEXT    NOT NULL,           -- 'rsync:user@host:/path' | 's3:bucket/prefix'
    backup_file  TEXT    NOT NULL,
    started_at   TEXT    NOT NULL,
    finished_at  TEXT    NOT NULL DEFAULT '',
    status       TEXT    NOT NULL DEFAULT 'running',
    bytes_sent   INTEGER NOT NULL DEFAULT 0,
    notes        TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_mirror_target_ts ON backup_mirror_runs(target, started_at DESC);
