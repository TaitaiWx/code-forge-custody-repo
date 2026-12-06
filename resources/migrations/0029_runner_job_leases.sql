ALTER TABLE jobs ADD COLUMN runner_token_hash TEXT NOT NULL DEFAULT '';
ALTER TABLE jobs ADD COLUMN runner_lease_until INTEGER NOT NULL DEFAULT 0;
ALTER TABLE jobs ADD COLUMN runner_deployment_id INTEGER REFERENCES deployments(id) ON DELETE SET NULL;
CREATE INDEX IF NOT EXISTS idx_jobs_runner_lease ON jobs(runner_lease_until)
    WHERE status = 'running' AND (runner_id IS NOT NULL OR runner_token_hash <> '');
CREATE INDEX IF NOT EXISTS idx_jobs_runner_token ON jobs(runner_token_hash) WHERE runner_token_hash <> '';
