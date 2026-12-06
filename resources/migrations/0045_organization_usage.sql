CREATE TABLE organization_usage_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    tracked_since_ms BIGINT NOT NULL
);
INSERT INTO organization_usage_state (id, tracked_since_ms)
VALUES (1, CAST(ROUND(unixepoch('now', 'subsec') * 1000) AS BIGINT));

-- History survives repository and organization deletion until retention expires.
CREATE TABLE organization_storage_samples (
    org_id BIGINT NOT NULL,
    day_ms BIGINT NOT NULL,
    observed_ms BIGINT NOT NULL,
    quota_bytes BIGINT NOT NULL,
    git_bytes BIGINT NOT NULL,
    lfs_bytes BIGINT NOT NULL,
    release_bytes BIGINT NOT NULL,
    artifact_bytes BIGINT NOT NULL,
    cache_bytes BIGINT NOT NULL,
    package_bytes BIGINT NOT NULL,
    reserved_bytes BIGINT NOT NULL,
    PRIMARY KEY (org_id, day_ms)
);
CREATE INDEX idx_org_storage_samples_day ON organization_storage_samples(day_ms);

CREATE TABLE organization_ci_attempts (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    org_id BIGINT NOT NULL,
    repo_id BIGINT NOT NULL,
    pipeline_id BIGINT NOT NULL,
    job_id BIGINT NOT NULL,
    executor TEXT NOT NULL CHECK (executor IN ('local', 'runner')),
    started_ms BIGINT NOT NULL,
    lease_until_ms BIGINT,
    finished_ms BIGINT CHECK (finished_ms >= started_ms),
    outcome TEXT NOT NULL DEFAULT ''
);
CREATE UNIQUE INDEX idx_org_ci_active_job ON organization_ci_attempts(job_id) WHERE finished_ms IS NULL;
CREATE INDEX idx_org_ci_active_pipeline ON organization_ci_attempts(pipeline_id) WHERE finished_ms IS NULL AND executor = 'local';
CREATE INDEX idx_org_ci_usage_period ON organization_ci_attempts(org_id, started_ms, finished_ms);
CREATE INDEX idx_org_ci_finished ON organization_ci_attempts(finished_ms) WHERE finished_ms IS NOT NULL;

CREATE TRIGGER record_organization_job_status AFTER UPDATE OF status ON jobs
WHEN OLD.status <> NEW.status
BEGIN
    UPDATE organization_ci_attempts
    SET finished_ms = MAX(started_ms, MIN(
            COALESCE(CAST(ROUND(unixepoch(NEW.finished_at, 'subsec') * 1000) AS BIGINT), CAST(ROUND(unixepoch('now', 'subsec') * 1000) AS BIGINT)),
            COALESCE(lease_until_ms, 9223372036854775807))),
        outcome = CASE
            WHEN lease_until_ms < COALESCE(CAST(ROUND(unixepoch(NEW.finished_at, 'subsec') * 1000) AS BIGINT), CAST(ROUND(unixepoch('now', 'subsec') * 1000) AS BIGINT)) THEN 'lease_expired'
            WHEN NEW.status IN ('success', 'failure', 'canceled') THEN NEW.status
            ELSE 'interrupted' END
    WHERE job_id = OLD.id AND finished_ms IS NULL AND OLD.status = 'running';

    INSERT INTO organization_ci_attempts (org_id, repo_id, pipeline_id, job_id, executor, started_ms, lease_until_ms)
    SELECT rw.owner_id, p.repo_id, p.id, NEW.id,
           CASE WHEN NEW.runner_id IS NULL THEN 'local' ELSE 'runner' END,
           CAST(ROUND(unixepoch(NEW.started_at, 'subsec') * 1000) AS BIGINT),
           NULLIF(CASE WHEN NEW.runner_id IS NULL THEN p.dispatch_until ELSE NEW.runner_lease_until END, 0)
    FROM pipelines p JOIN repository_workspaces rw ON rw.repo_id = p.repo_id
    WHERE p.id = NEW.pipeline_id AND rw.kind = 'organization' AND NEW.status = 'running'
      AND unixepoch(NEW.started_at, 'subsec') IS NOT NULL;
END;

CREATE TRIGGER renew_organization_runner_attempt AFTER UPDATE OF runner_lease_until ON jobs
WHEN OLD.status = 'running' AND NEW.status = 'running' AND NEW.runner_lease_until > OLD.runner_lease_until
BEGIN
    UPDATE organization_ci_attempts SET lease_until_ms = NEW.runner_lease_until
    WHERE job_id = NEW.id AND finished_ms IS NULL AND executor = 'runner';
END;

CREATE TRIGGER record_organization_pipeline_lease AFTER UPDATE OF dispatch_token, dispatch_until ON pipelines
WHEN OLD.dispatch_token <> '' AND (NEW.dispatch_token <> OLD.dispatch_token OR NEW.dispatch_until > OLD.dispatch_until)
BEGIN
    UPDATE organization_ci_attempts SET lease_until_ms = NEW.dispatch_until
    WHERE pipeline_id = NEW.id AND finished_ms IS NULL AND executor = 'local'
      AND NEW.dispatch_token = OLD.dispatch_token;

    UPDATE organization_ci_attempts
    SET finished_ms = MAX(started_ms, MIN(CAST(ROUND(unixepoch('now', 'subsec') * 1000) AS BIGINT),
                                         COALESCE(lease_until_ms, 9223372036854775807))),
        outcome = CASE
            WHEN NEW.status = 'canceled' THEN 'canceled'
            WHEN lease_until_ms < CAST(ROUND(unixepoch('now', 'subsec') * 1000) AS BIGINT) THEN 'lease_expired'
            WHEN NEW.status = 'failure' THEN 'failure'
            ELSE 'interrupted' END
    WHERE pipeline_id = NEW.id AND finished_ms IS NULL AND executor = 'local'
      AND NEW.dispatch_token <> OLD.dispatch_token;
END;

CREATE TRIGGER close_deleted_organization_job BEFORE DELETE ON jobs
BEGIN
    UPDATE organization_ci_attempts
    SET finished_ms = MAX(started_ms, MIN(CAST(ROUND(unixepoch('now', 'subsec') * 1000) AS BIGINT),
                                         COALESCE(lease_until_ms, 9223372036854775807))),
        outcome = 'deleted'
    WHERE job_id = OLD.id AND finished_ms IS NULL;
END;
