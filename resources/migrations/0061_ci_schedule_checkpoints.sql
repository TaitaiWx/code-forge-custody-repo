CREATE TABLE ci_schedule_checkpoints (
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    workflow TEXT NOT NULL,
    configuration_hash TEXT NOT NULL,
    checked_through INTEGER NOT NULL,
    PRIMARY KEY (repo_id, workflow)
);
