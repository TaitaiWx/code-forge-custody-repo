CREATE TABLE tag_protections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    pattern TEXT NOT NULL,
    allowed_to_create TEXT NOT NULL CHECK (allowed_to_create IN ('administrators', 'writers', 'nobody')),
    created_at TEXT NOT NULL,
    UNIQUE (repo_id, pattern)
);
