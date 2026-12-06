ALTER TABLE merge_queue_settings ADD COLUMN dependency_scan_job TEXT NOT NULL DEFAULT '';

CREATE TABLE dependency_reports (
    job_id INTEGER PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    content_digest TEXT NOT NULL,
    package_count INTEGER NOT NULL CHECK (package_count > 0),
    finding_count INTEGER NOT NULL CHECK (finding_count >= 0),
    findings TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_dependency_reports_created ON dependency_reports(created_at);
