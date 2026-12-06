CREATE TABLE organization_usage_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    tracked_since_ms BIGINT NOT NULL
);
INSERT INTO organization_usage_state (id, tracked_since_ms)
VALUES (1, CAST(FLOOR(EXTRACT(EPOCH FROM clock_timestamp()) * 1000) AS BIGINT));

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
    id BIGSERIAL PRIMARY KEY,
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

CREATE FUNCTION record_organization_job_status() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    stop_ms BIGINT;
BEGIN
    IF OLD.status = 'running' THEN
        stop_ms := CAST(FLOOR(EXTRACT(EPOCH FROM COALESCE(NULLIF(NEW.finished_at, '')::timestamptz, clock_timestamp())) * 1000) AS BIGINT);
        UPDATE organization_ci_attempts
        SET finished_ms = GREATEST(started_ms, LEAST(stop_ms, lease_until_ms)),
            outcome = CASE
                WHEN lease_until_ms < stop_ms THEN 'lease_expired'
                WHEN NEW.status IN ('success', 'failure', 'canceled') THEN NEW.status
                ELSE 'interrupted' END
        WHERE job_id = OLD.id AND finished_ms IS NULL;
    END IF;

    IF NEW.status = 'running' AND NULLIF(NEW.started_at, '') IS NOT NULL THEN
        INSERT INTO organization_ci_attempts (org_id, repo_id, pipeline_id, job_id, executor, started_ms, lease_until_ms)
        SELECT rw.owner_id, p.repo_id, p.id, NEW.id,
               CASE WHEN NEW.runner_id IS NULL THEN 'local' ELSE 'runner' END,
               CAST(FLOOR(EXTRACT(EPOCH FROM NEW.started_at::timestamptz) * 1000) AS BIGINT),
               NULLIF(CASE WHEN NEW.runner_id IS NULL THEN p.dispatch_until ELSE NEW.runner_lease_until END, 0)
        FROM pipelines p JOIN repository_workspaces rw ON rw.repo_id = p.repo_id
        WHERE p.id = NEW.pipeline_id AND rw.kind = 'organization';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER record_organization_job_status AFTER UPDATE OF status ON jobs
FOR EACH ROW WHEN (OLD.status <> NEW.status) EXECUTE FUNCTION record_organization_job_status();

CREATE FUNCTION renew_organization_runner_attempt() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE organization_ci_attempts SET lease_until_ms = NEW.runner_lease_until
    WHERE job_id = NEW.id AND finished_ms IS NULL AND executor = 'runner';
    RETURN NEW;
END;
$$;
CREATE TRIGGER renew_organization_runner_attempt AFTER UPDATE OF runner_lease_until ON jobs FOR EACH ROW
WHEN (OLD.status = 'running' AND NEW.status = 'running' AND NEW.runner_lease_until > OLD.runner_lease_until)
EXECUTE FUNCTION renew_organization_runner_attempt();

CREATE FUNCTION record_organization_pipeline_lease() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    stop_ms BIGINT;
BEGIN
    IF NEW.dispatch_token = OLD.dispatch_token THEN
        UPDATE organization_ci_attempts SET lease_until_ms = NEW.dispatch_until
        WHERE pipeline_id = NEW.id AND finished_ms IS NULL AND executor = 'local';
    ELSE
        stop_ms := CAST(FLOOR(EXTRACT(EPOCH FROM clock_timestamp()) * 1000) AS BIGINT);
        UPDATE organization_ci_attempts
        SET finished_ms = GREATEST(started_ms, LEAST(stop_ms, lease_until_ms)),
            outcome = CASE
                WHEN NEW.status = 'canceled' THEN 'canceled'
                WHEN lease_until_ms < stop_ms THEN 'lease_expired'
                WHEN NEW.status = 'failure' THEN 'failure'
                ELSE 'interrupted' END
        WHERE pipeline_id = NEW.id AND finished_ms IS NULL AND executor = 'local';
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER record_organization_pipeline_lease AFTER UPDATE OF dispatch_token, dispatch_until ON pipelines
FOR EACH ROW WHEN (OLD.dispatch_token <> '' AND (NEW.dispatch_token <> OLD.dispatch_token OR NEW.dispatch_until > OLD.dispatch_until))
EXECUTE FUNCTION record_organization_pipeline_lease();

CREATE FUNCTION close_deleted_organization_job() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE organization_ci_attempts
    SET finished_ms = GREATEST(started_ms, LEAST(CAST(FLOOR(EXTRACT(EPOCH FROM clock_timestamp()) * 1000) AS BIGINT), lease_until_ms)),
        outcome = 'deleted'
    WHERE job_id = OLD.id AND finished_ms IS NULL;
    RETURN OLD;
END;
$$;
CREATE TRIGGER close_deleted_organization_job BEFORE DELETE ON jobs
FOR EACH ROW EXECUTE FUNCTION close_deleted_organization_job();
