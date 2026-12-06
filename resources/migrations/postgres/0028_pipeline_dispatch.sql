ALTER TABLE pipelines ADD COLUMN dispatch_ready INTEGER NOT NULL DEFAULT 0;
ALTER TABLE pipelines ADD COLUMN dispatch_token TEXT NOT NULL DEFAULT '';
ALTER TABLE pipelines ADD COLUMN dispatch_until BIGINT NOT NULL DEFAULT 0;
ALTER TABLE jobs ADD COLUMN manual_triggered INTEGER NOT NULL DEFAULT 0;

-- Adopt work already accepted by a previous executable. Parked pipelines
-- are examined once to recover transitions recorded before an upgrade.
UPDATE pipelines SET dispatch_ready = 1
WHERE status IN ('pending', 'running', 'awaiting_approval');

CREATE INDEX idx_pipelines_dispatch_ready ON pipelines(dispatch_ready, id)
WHERE status IN ('pending', 'running', 'awaiting_approval');
CREATE INDEX idx_pipelines_dispatch_until ON pipelines(dispatch_until)
WHERE dispatch_until > 0 AND status IN ('pending', 'running', 'awaiting_approval');

CREATE INDEX idx_open_pr_source_ci ON pull_requests(repo_id, source_branch)
WHERE state = 'open' AND source_repo_id IS NULL;
