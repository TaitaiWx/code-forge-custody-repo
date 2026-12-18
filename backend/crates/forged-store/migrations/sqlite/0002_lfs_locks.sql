CREATE TABLE lfs_locks (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    path TEXT NOT NULL,
    owner_id BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    locked_at TEXT NOT NULL,
    UNIQUE (repo_id, path)
);
CREATE INDEX lfs_locks_page ON lfs_locks(repo_id, id);
CREATE INDEX lfs_locks_owner ON lfs_locks(owner_id);
