-- Round 4: forks, wiki, workflow_dispatch + cron triggers, audit log refinement.

-- Fork: parent_id links the fork back to its source.
ALTER TABLE repos ADD COLUMN parent_id INTEGER REFERENCES repos(id) ON DELETE SET NULL;

-- Track when a scheduled (cron) workflow last fired so we don't double-trigger.
CREATE TABLE IF NOT EXISTS scheduled_runs (
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    schedule   TEXT    NOT NULL,                -- the cron expression as written
    last_at    TEXT    NOT NULL,
    PRIMARY KEY (repo_id, schedule)
);

-- Wiki has its own bare repo on disk at <reposDir>/<owner>/<name>.wiki.git.
-- We don't need a separate DB table — pages are markdown files in that repo.
-- Just record a flag per repo so we know whether wiki was ever initialized.
ALTER TABLE repos ADD COLUMN wiki_enabled INTEGER NOT NULL DEFAULT 1;
