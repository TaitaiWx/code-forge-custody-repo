ALTER TABLE merge_queue_settings ADD COLUMN sast_scan_job TEXT NOT NULL DEFAULT '';

CREATE TABLE sast_reports (
    job_id BIGINT PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    attempt_token_hash TEXT NOT NULL,
    content_digest TEXT NOT NULL,
    scanner TEXT NOT NULL,
    scanned_files BIGINT NOT NULL CHECK (scanned_files >= 0),
    complete BIGINT NOT NULL CHECK (complete IN (0, 1) AND (complete = 0 OR scanned_files > 0)),
    finding_count BIGINT NOT NULL CHECK (finding_count >= 0),
    findings TEXT NOT NULL,
    created_at TEXT NOT NULL
);
CREATE INDEX idx_sast_reports_created ON sast_reports(created_at);
