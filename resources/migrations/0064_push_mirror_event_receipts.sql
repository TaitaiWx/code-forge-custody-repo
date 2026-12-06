CREATE TABLE push_mirror_event_receipts (
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    event_id TEXT NOT NULL,
    PRIMARY KEY (repo_id, event_id)
) WITHOUT ROWID;
