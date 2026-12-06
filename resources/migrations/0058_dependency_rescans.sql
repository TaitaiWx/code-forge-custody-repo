ALTER TABLE dependency_reports ADD COLUMN attempt_token_hash TEXT NOT NULL DEFAULT '';
UPDATE dependency_reports SET attempt_token_hash = (
    SELECT runner_token_hash FROM jobs WHERE jobs.id = dependency_reports.job_id
);

CREATE TABLE dependency_rescans (
    job_id INTEGER PRIMARY KEY REFERENCES dependency_reports(job_id) ON DELETE CASCADE,
    inventory TEXT NOT NULL,
    source TEXT NOT NULL DEFAULT '',
    status TEXT NOT NULL DEFAULT 'pending' CHECK (status IN ('pending', 'complete', 'unavailable')),
    checked_at TEXT NOT NULL DEFAULT '',
    finding_count INTEGER NOT NULL DEFAULT 0 CHECK (finding_count >= 0),
    findings TEXT NOT NULL DEFAULT '[]',
    due_at INTEGER NOT NULL DEFAULT 0,
    lease_until INTEGER NOT NULL DEFAULT 0,
    lease_token TEXT NOT NULL DEFAULT ''
);
CREATE INDEX idx_dependency_rescans_due ON dependency_rescans(due_at, job_id);
