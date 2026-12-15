-- PostgreSQL schema for a new Forge installation.

CREATE EXTENSION IF NOT EXISTS citext;

-- Trigger functions

CREATE FUNCTION alert_clear_pending() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    NEW.evaluation_revision := NEW.evaluation_revision + 1;
    DELETE FROM alert_deliveries WHERE alert_id = NEW.id;
    RETURN NEW;
END;
$$;

CREATE FUNCTION close_deleted_organization_job() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    UPDATE organization_ci_attempts
    SET finished_ms = GREATEST(started_ms, LEAST(CAST(FLOOR(EXTRACT(EPOCH FROM clock_timestamp()) * 1000) AS BIGINT), lease_until_ms)),
        outcome = 'deleted'
    WHERE job_id = OLD.id AND finished_ms IS NULL;
    RETURN OLD;
END;
$$;

CREATE FUNCTION enqueue_ci_cache_blob_deletion() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF TG_OP = 'UPDATE' THEN
        IF OLD.blob_path = NEW.blob_path THEN
            RETURN NEW;
        END IF;
    END IF;
    INSERT INTO ci_cache_blob_deletions (blob_path, repo_id) VALUES (OLD.blob_path, OLD.repo_id)
    ON CONFLICT (blob_path) DO NOTHING;
    RETURN OLD;
END;
$$;

CREATE FUNCTION enqueue_release_asset_deletion() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    INSERT INTO release_asset_deletions (release_id, storage_path)
    VALUES (OLD.release_id, OLD.storage_path);
    RETURN OLD;
END;
$$;

CREATE FUNCTION queue_audit_sink_delivery() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    IF NEW.action <> '' THEN
        INSERT INTO audit_sink_deliveries (sink_id, event_id, generation)
        SELECT sink.id, NEW.id, sink.delivery_generation
        FROM audit_sinks AS sink
        WHERE sink.enabled <> 0
        ORDER BY sink.id
        FOR KEY SHARE OF sink;
    END IF;
    RETURN NEW;
END;
$$;

CREATE FUNCTION record_organization_job_status() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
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

CREATE FUNCTION record_organization_pipeline_lease() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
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

CREATE FUNCTION renew_organization_runner_attempt() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    UPDATE organization_ci_attempts SET lease_until_ms = NEW.runner_lease_until
    WHERE job_id = NEW.id AND finished_ms IS NULL AND executor = 'runner';
    RETURN NEW;
END;
$$;

CREATE FUNCTION reserve_account_namespace() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
DECLARE
    old_name citext;
    new_name citext;
    remaining bigint;
BEGIN
    IF TG_TABLE_NAME = 'users' THEN
        IF TG_OP <> 'INSERT' THEN old_name := OLD.username; END IF;
        IF TG_OP <> 'DELETE' THEN new_name := NEW.username; END IF;
    ELSE
        IF TG_OP <> 'INSERT' THEN old_name := OLD.name; END IF;
        IF TG_OP <> 'DELETE' THEN new_name := NEW.name; END IF;
    END IF;
    IF old_name IS NOT DISTINCT FROM new_name THEN RETURN NULL; END IF;
    IF new_name IS NOT NULL THEN
        INSERT INTO account_namespace_claims(name, holders) VALUES (new_name, 1);
    END IF;
    IF old_name IS NOT NULL THEN
        UPDATE account_namespace_claims SET holders = holders - 1
        WHERE name = old_name RETURNING holders INTO remaining;
        IF remaining = 0 THEN
            DELETE FROM account_namespace_claims WHERE name = old_name;
        END IF;
    END IF;
    RETURN NULL;
END;
$$;

CREATE FUNCTION reset_audit_sink_deliveries() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    NEW.delivery_generation := OLD.delivery_generation + 1;
    DELETE FROM audit_sink_deliveries WHERE sink_id = NEW.id;
    RETURN NEW;
END;
$$;

CREATE FUNCTION sync_search_entity() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
DECLARE
    source_id bigint := CASE WHEN TG_OP = 'DELETE' THEN OLD.id ELSE NEW.id END;
BEGIN
    DELETE FROM entity_index e WHERE e.kind = TG_ARGV[0] AND e.id = source_id;
    INSERT INTO entity_index(kind, id, name, description)
    SELECT e.kind, e.id, e.name, e.description FROM searchable_entities e
    WHERE e.kind = TG_ARGV[0] AND e.id = source_id;
    RETURN NULL;
END;
$$;

CREATE FUNCTION sync_search_namespace() RETURNS trigger
    LANGUAGE plpgsql
    AS $$
BEGIN
    UPDATE entity_index e SET name = source.name
    FROM searchable_entities source JOIN repos r ON source.kind = 'repo' AND r.id = source.id
    WHERE e.kind = 'repo' AND e.id = r.id
        AND ((TG_TABLE_NAME = 'users' AND r.owner_id = NEW.id AND r.org_id IS NULL)
             OR (TG_TABLE_NAME = 'orgs' AND r.org_id = NEW.id));
    RETURN NULL;
END;
$$;

-- Tables, views, and sequences

CREATE TABLE account_namespace_claims (
    name citext NOT NULL,
    holders bigint NOT NULL,
    CONSTRAINT account_namespace_claims_holders_check CHECK ((holders >= 0))
);

CREATE TABLE activity_log (
    id bigint NOT NULL,
    repo_id bigint,
    actor_id bigint,
    kind text NOT NULL,
    payload text NOT NULL,
    created_at text NOT NULL,
    push_event_key text
);

CREATE SEQUENCE activity_log_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE activity_log_id_seq OWNED BY activity_log.id;

CREATE TABLE alert_deliveries (
    id bigint NOT NULL,
    alert_id bigint NOT NULL,
    state text NOT NULL,
    value double precision NOT NULL,
    fired_at text NOT NULL,
    available_at_ms bigint NOT NULL,
    lease_until_ms bigint DEFAULT 0 NOT NULL,
    lease_token text DEFAULT ''::text NOT NULL,
    attempts bigint DEFAULT 0 NOT NULL,
    CONSTRAINT alert_deliveries_state_check CHECK ((state = ANY (ARRAY['ok'::text, 'firing'::text])))
);

CREATE SEQUENCE alert_deliveries_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE alert_deliveries_id_seq OWNED BY alert_deliveries.id;

CREATE TABLE alert_evaluator (
    id bigint NOT NULL,
    lease_token text DEFAULT ''::text NOT NULL,
    lease_until_ms bigint DEFAULT 0 NOT NULL,
    CONSTRAINT alert_evaluator_id_check CHECK ((id = 1))
);

CREATE TABLE alerts (
    id bigint NOT NULL,
    name text NOT NULL,
    metric text NOT NULL,
    op text DEFAULT '>'::text NOT NULL,
    threshold double precision NOT NULL,
    webhook_url text NOT NULL,
    transformer text DEFAULT 'raw'::text NOT NULL,
    state text DEFAULT 'ok'::text NOT NULL,
    last_value double precision DEFAULT 0 NOT NULL,
    last_fired_at text DEFAULT ''::text NOT NULL,
    last_recovered_at text DEFAULT ''::text NOT NULL,
    enabled bigint DEFAULT 1 NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    evaluation_revision bigint DEFAULT 0 NOT NULL
);

CREATE SEQUENCE alerts_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE alerts_id_seq OWNED BY alerts.id;

CREATE TABLE audit_events (
    id bigint NOT NULL,
    ts text NOT NULL,
    actor_id bigint,
    actor_name text DEFAULT ''::text NOT NULL,
    action text NOT NULL,
    target_type text DEFAULT ''::text NOT NULL,
    target_id bigint DEFAULT 0 NOT NULL,
    target_name text DEFAULT ''::text NOT NULL,
    ip text DEFAULT ''::text NOT NULL,
    user_agent text DEFAULT ''::text NOT NULL,
    detail text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE audit_events_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE audit_events_id_seq OWNED BY audit_events.id;

CREATE TABLE audit_sink_deliveries (
    id bigint NOT NULL,
    sink_id bigint NOT NULL,
    event_id bigint NOT NULL,
    generation bigint NOT NULL,
    attempts bigint DEFAULT 0 NOT NULL,
    available_at_ms bigint DEFAULT 0 NOT NULL,
    lease_until_ms bigint DEFAULT 0 NOT NULL,
    lease_token text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE audit_sink_deliveries_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE audit_sink_deliveries_id_seq OWNED BY audit_sink_deliveries.id;

CREATE TABLE audit_sinks (
    id bigint NOT NULL,
    kind text NOT NULL,
    target text NOT NULL,
    enabled bigint DEFAULT 1 NOT NULL,
    secret text DEFAULT ''::text NOT NULL,
    filter text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    last_ok_at text DEFAULT ''::text NOT NULL,
    last_err_at text DEFAULT ''::text NOT NULL,
    last_err_msg text DEFAULT ''::text NOT NULL,
    delivery_generation bigint DEFAULT 0 NOT NULL
);

CREATE SEQUENCE audit_sinks_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE audit_sinks_id_seq OWNED BY audit_sinks.id;

CREATE TABLE auth_challenges (
    token_hash text NOT NULL,
    kind text NOT NULL,
    binding text NOT NULL,
    user_id bigint,
    payload text NOT NULL,
    expires_at_ms bigint NOT NULL
);

CREATE TABLE backup_mirror_runs (
    id bigint NOT NULL,
    target text NOT NULL,
    backup_file text NOT NULL,
    started_at text NOT NULL,
    finished_at text DEFAULT ''::text NOT NULL,
    status text DEFAULT 'running'::text NOT NULL,
    bytes_sent bigint DEFAULT 0 NOT NULL,
    notes text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE backup_mirror_runs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE backup_mirror_runs_id_seq OWNED BY backup_mirror_runs.id;

CREATE TABLE branch_protections (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    pattern text NOT NULL,
    require_pr bigint DEFAULT 1 NOT NULL,
    block_force_push bigint DEFAULT 1 NOT NULL,
    block_deletion bigint DEFAULT 1 NOT NULL,
    created_at text NOT NULL,
    required_approvals bigint DEFAULT 0 NOT NULL,
    dismiss_stale_on_push bigint DEFAULT 0 NOT NULL,
    require_codeowner_review bigint DEFAULT 0 NOT NULL,
    require_threads_resolved bigint DEFAULT 0 NOT NULL
);

CREATE SEQUENCE branch_protections_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE branch_protections_id_seq OWNED BY branch_protections.id;

CREATE TABLE ci_artifact_deletions (
    id bigint NOT NULL,
    pipeline_id bigint NOT NULL,
    job_id bigint NOT NULL,
    storage_path text NOT NULL,
    next_attempt_at bigint DEFAULT 0 NOT NULL
);

CREATE TABLE ci_artifact_pending_objects (
    upload_id text NOT NULL,
    pipeline_id bigint NOT NULL,
    job_id bigint NOT NULL,
    storage_path text NOT NULL,
    expires_at bigint NOT NULL,
    cleanup_after bigint NOT NULL,
    cleanup_lease_until bigint DEFAULT 0 NOT NULL
);

CREATE TABLE ci_artifacts (
    id bigint NOT NULL,
    pipeline_id bigint NOT NULL,
    job_id bigint NOT NULL,
    name text NOT NULL,
    size_bytes bigint NOT NULL,
    storage_path text NOT NULL,
    created_at text NOT NULL
);

CREATE SEQUENCE ci_artifacts_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE ci_artifacts_id_seq OWNED BY ci_artifacts.id;

CREATE TABLE ci_cache (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    cache_key text NOT NULL,
    version_hash text NOT NULL,
    blob_path text NOT NULL,
    blob_size bigint NOT NULL,
    sha256 text NOT NULL,
    created_at text NOT NULL,
    last_used_at text NOT NULL,
    ref_scope text DEFAULT ''::text NOT NULL
);

CREATE TABLE ci_cache_blob_deletions (
    blob_path text NOT NULL,
    repo_id bigint NOT NULL,
    retry_at bigint DEFAULT 0 NOT NULL
);

CREATE SEQUENCE ci_cache_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE ci_cache_id_seq OWNED BY ci_cache.id;

CREATE TABLE ci_schedule_checkpoints (
    repo_id bigint NOT NULL,
    workflow text NOT NULL,
    configuration_hash text NOT NULL,
    checked_through bigint NOT NULL
);

CREATE TABLE ci_secrets (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    name text NOT NULL,
    encrypted text NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL
);

CREATE SEQUENCE ci_secrets_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE ci_secrets_id_seq OWNED BY ci_secrets.id;

CREATE TABLE ci_workspace_dispatch (
    workspace_id text NOT NULL,
    pipeline_limit integer DEFAULT 4 NOT NULL,
    runner_job_limit integer DEFAULT 16 NOT NULL,
    last_pipeline_dispatch bigint DEFAULT 0 NOT NULL,
    last_runner_dispatch bigint DEFAULT 0 NOT NULL,
    CONSTRAINT ci_workspace_dispatch_pipeline_limit_check CHECK (((pipeline_limit >= 1) AND (pipeline_limit <= 1024))),
    CONSTRAINT ci_workspace_dispatch_runner_job_limit_check CHECK (((runner_job_limit >= 1) AND (runner_job_limit <= 4096)))
);

CREATE TABLE code_embeddings (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    file_path text NOT NULL,
    sha256 text NOT NULL,
    dim bigint NOT NULL,
    vector bytea NOT NULL,
    snippet text DEFAULT ''::text NOT NULL,
    updated_at text NOT NULL,
    model text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE code_embeddings_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE code_embeddings_id_seq OWNED BY code_embeddings.id;

CREATE TABLE commit_signatures (
    repo_id bigint NOT NULL,
    commit_sha text NOT NULL,
    verified bigint DEFAULT 0 NOT NULL,
    signer text DEFAULT ''::text NOT NULL,
    method text DEFAULT ''::text NOT NULL,
    checked_at text NOT NULL
);

CREATE TABLE dependency_reports (
    job_id bigint NOT NULL,
    content_digest text NOT NULL,
    package_count bigint NOT NULL,
    finding_count bigint NOT NULL,
    findings text NOT NULL,
    created_at text NOT NULL,
    attempt_token_hash text DEFAULT ''::text NOT NULL,
    CONSTRAINT dependency_reports_finding_count_check CHECK ((finding_count >= 0)),
    CONSTRAINT dependency_reports_package_count_check CHECK ((package_count > 0))
);

CREATE TABLE dependency_rescans (
    job_id bigint NOT NULL,
    inventory text NOT NULL,
    source text DEFAULT ''::text NOT NULL,
    status text DEFAULT 'pending'::text NOT NULL,
    checked_at text DEFAULT ''::text NOT NULL,
    finding_count bigint DEFAULT 0 NOT NULL,
    findings text DEFAULT '[]'::text NOT NULL,
    due_at bigint DEFAULT 0 NOT NULL,
    lease_until bigint DEFAULT 0 NOT NULL,
    lease_token text DEFAULT ''::text NOT NULL,
    CONSTRAINT dependency_rescans_finding_count_check CHECK ((finding_count >= 0)),
    CONSTRAINT dependency_rescans_status_check CHECK ((status = ANY (ARRAY['pending'::text, 'complete'::text, 'unavailable'::text])))
);

CREATE TABLE deployment_deliveries (
    deployment_id bigint NOT NULL,
    sync_state text DEFAULT ''::text NOT NULL,
    requested_at text DEFAULT ''::text NOT NULL,
    observed_at text DEFAULT ''::text NOT NULL,
    sync_status text DEFAULT ''::text NOT NULL,
    health_status text DEFAULT ''::text NOT NULL,
    revision text DEFAULT ''::text NOT NULL,
    operation_phase text DEFAULT ''::text NOT NULL,
    CONSTRAINT deployment_deliveries_sync_state_check CHECK ((sync_state = ANY (ARRAY[''::text, 'dispatching'::text, 'submitted'::text, 'unknown'::text])))
);

CREATE TABLE deployments (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    environment_id bigint NOT NULL,
    environment_name text NOT NULL,
    commit_sha text NOT NULL,
    branch text DEFAULT ''::text NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    pipeline_id bigint,
    triggered_by bigint,
    triggered_by_name text DEFAULT ''::text NOT NULL,
    approved_by bigint,
    approved_by_name text DEFAULT ''::text NOT NULL,
    log_url text DEFAULT ''::text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    finished_at text DEFAULT ''::text NOT NULL,
    gitops_revision text DEFAULT ''::text NOT NULL,
    argo_application text DEFAULT ''::text NOT NULL,
    argo_namespace text DEFAULT ''::text NOT NULL,
    argo_project text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE deployments_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE deployments_id_seq OWNED BY deployments.id;

CREATE TABLE email_verifications (
    token text NOT NULL,
    user_id bigint NOT NULL,
    email text NOT NULL,
    created_at text NOT NULL,
    expires_at text NOT NULL,
    used_at text
);

CREATE TABLE entity_index (
    kind text NOT NULL,
    id bigint NOT NULL,
    name text DEFAULT ''::text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    fts tsvector GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, ((
CASE
    WHEN (kind = 'repo'::text) THEN translate(name, '/'::text, ' '::text)
    ELSE name
END || ' '::text) || description))) STORED
);

CREATE TABLE environments (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    name text NOT NULL,
    url text DEFAULT ''::text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    require_approval bigint DEFAULT 0 NOT NULL,
    branch_pattern text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL
);

CREATE SEQUENCE environments_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE environments_id_seq OWNED BY environments.id;

CREATE TABLE file_index (
    repo_id bigint NOT NULL,
    ref text NOT NULL,
    path text NOT NULL,
    content text DEFAULT ''::text NOT NULL,
    fts tsvector GENERATED ALWAYS AS (to_tsvector('simple'::regconfig, ((COALESCE(path, ''::text) || ' '::text) || COALESCE(content, ''::text)))) STORED
);

CREATE TABLE gpg_key_issuers (
    gpg_key_id bigint NOT NULL,
    handle text NOT NULL
);

CREATE TABLE gpg_keys (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    key_id text NOT NULL,
    fingerprint text NOT NULL,
    public_key text NOT NULL,
    emails text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL
);

CREATE SEQUENCE gpg_keys_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE gpg_keys_id_seq OWNED BY gpg_keys.id;

CREATE TABLE group_merge_approvals (
    org_id bigint NOT NULL,
    branch text NOT NULL,
    required_approvals integer NOT NULL,
    CONSTRAINT group_merge_approvals_required_approvals_check CHECK (((required_approvals >= 1) AND (required_approvals <= 100)))
);

CREATE TABLE identities (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    provider text NOT NULL,
    sub text NOT NULL,
    email text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    issuer text DEFAULT ''::text NOT NULL,
    revoked_at text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE identities_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE identities_id_seq OWNED BY identities.id;

CREATE TABLE imports (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    source_url text NOT NULL,
    target_repo bigint,
    status text DEFAULT 'pending'::text NOT NULL,
    error text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    finished_at text,
    batch_id text,
    destination_scope text DEFAULT ''::text NOT NULL,
    destination_name text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE imports_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE imports_id_seq OWNED BY imports.id;

CREATE TABLE issue_board_cards (
    id bigint NOT NULL,
    board_id bigint NOT NULL,
    column_id bigint NOT NULL,
    issue_id bigint NOT NULL,
    "position" double precision DEFAULT 0 NOT NULL,
    updated_at text NOT NULL
);

CREATE SEQUENCE issue_board_cards_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE issue_board_cards_id_seq OWNED BY issue_board_cards.id;

CREATE TABLE issue_board_columns (
    id bigint NOT NULL,
    board_id bigint NOT NULL,
    title text NOT NULL,
    label_id bigint,
    state text DEFAULT ''::text NOT NULL,
    "position" bigint DEFAULT 0 NOT NULL,
    created_at text NOT NULL
);

CREATE SEQUENCE issue_board_columns_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE issue_board_columns_id_seq OWNED BY issue_board_columns.id;

CREATE TABLE issue_boards (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    name text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL
);

CREATE SEQUENCE issue_boards_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE issue_boards_id_seq OWNED BY issue_boards.id;

CREATE TABLE issue_comments (
    id bigint NOT NULL,
    issue_id bigint NOT NULL,
    author_id bigint NOT NULL,
    body text NOT NULL,
    created_at text NOT NULL,
    github_key TEXT,
    github_author TEXT
);

CREATE SEQUENCE issue_comments_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE issue_comments_id_seq OWNED BY issue_comments.id;

CREATE TABLE issue_labels (
    issue_id bigint NOT NULL,
    label_id bigint NOT NULL
);

CREATE TABLE issues (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    number bigint NOT NULL,
    title text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    state text DEFAULT 'open'::text NOT NULL,
    author_id bigint NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    closed_at text,
    milestone_id bigint,
    github_key TEXT,
    github_author TEXT,
    assignee_id bigint,
    estimate_minutes BIGINT NOT NULL DEFAULT 0 CHECK (estimate_minutes BETWEEN 0 AND 5256000)
);

CREATE SEQUENCE issues_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE issues_id_seq OWNED BY issues.id;

CREATE TABLE job_logs (
    job_id bigint NOT NULL,
    seq bigint NOT NULL,
    "timestamp" text NOT NULL,
    stream text DEFAULT 'stdout'::text NOT NULL,
    line text NOT NULL
);

CREATE TABLE jobs (
    id bigint NOT NULL,
    pipeline_id bigint NOT NULL,
    name text NOT NULL,
    image text DEFAULT ''::text NOT NULL,
    status text DEFAULT 'pending'::text NOT NULL,
    exit_code bigint DEFAULT 0 NOT NULL,
    started_at text,
    finished_at text,
    needs text DEFAULT ''::text NOT NULL,
    matrix_key text DEFAULT ''::text NOT NULL,
    timeout_seconds bigint DEFAULT 0 NOT NULL,
    runner_id bigint,
    claimed_at text,
    labels text DEFAULT ''::text NOT NULL,
    manual_triggered integer DEFAULT 0 NOT NULL,
    runner_token_hash text DEFAULT ''::text NOT NULL,
    runner_lease_until bigint DEFAULT 0 NOT NULL,
    runner_deployment_id bigint,
    runner_service_level integer DEFAULT 0 NOT NULL,
    CONSTRAINT jobs_runner_service_level_check CHECK (((runner_service_level >= 0) AND (runner_service_level <= 3)))
);

CREATE SEQUENCE jobs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE jobs_id_seq OWNED BY jobs.id;

CREATE TABLE labels (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    name text NOT NULL,
    color text DEFAULT '#7aa2ff'::text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL
);

CREATE SEQUENCE labels_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE labels_id_seq OWNED BY labels.id;

CREATE TABLE lfs_objects (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    oid text NOT NULL,
    size bigint NOT NULL,
    blob_path text NOT NULL,
    created_at text NOT NULL,
    last_used_at text NOT NULL
);

CREATE SEQUENCE lfs_objects_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE lfs_objects_id_seq OWNED BY lfs_objects.id;

CREATE TABLE login_history (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    ts text NOT NULL,
    ip text DEFAULT ''::text NOT NULL,
    user_agent text DEFAULT ''::text NOT NULL,
    method text DEFAULT 'password'::text NOT NULL,
    success bigint DEFAULT 1 NOT NULL,
    fail_reason text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE login_history_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE login_history_id_seq OWNED BY login_history.id;

CREATE TABLE merge_queue_entries (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    pr_id bigint NOT NULL,
    queued_by bigint,
    target_branch text NOT NULL,
    head_sha text NOT NULL,
    base_sha text DEFAULT ''::text NOT NULL,
    candidate_sha text DEFAULT ''::text NOT NULL,
    workflow text DEFAULT ''::text NOT NULL,
    pipeline_id bigint,
    status text DEFAULT 'queued'::text NOT NULL,
    reason text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    checked_at text DEFAULT ''::text NOT NULL,
    started_at text DEFAULT ''::text NOT NULL,
    cleanup_pending bigint DEFAULT 0 NOT NULL,
    CONSTRAINT merge_queue_entries_status_check CHECK ((status = ANY (ARRAY['queued'::text, 'checking'::text, 'merged'::text, 'failed'::text, 'canceled'::text])))
);

CREATE SEQUENCE merge_queue_entries_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE merge_queue_entries_id_seq OWNED BY merge_queue_entries.id;

CREATE TABLE merge_queue_settings (
    repo_id bigint NOT NULL,
    branch text NOT NULL,
    workflow text NOT NULL,
    dependency_scan_job text DEFAULT ''::text NOT NULL,
    sast_scan_job text DEFAULT ''::text NOT NULL
);

CREATE TABLE milestones (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    title text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    state text DEFAULT 'open'::text NOT NULL,
    due_at text,
    created_at text NOT NULL,
    closed_at text
);

CREATE SEQUENCE milestones_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE milestones_id_seq OWNED BY milestones.id;

CREATE TABLE orgs (
    id bigint NOT NULL,
    name citext NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    creator_id bigint NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    require_2fa bigint DEFAULT 0 NOT NULL,
    require_sso bigint DEFAULT 0 NOT NULL,
    allow_public_repos bigint DEFAULT 1 NOT NULL,
    allow_repo_creation bigint DEFAULT 1 NOT NULL,
    default_repo_visibility text DEFAULT 'private'::text NOT NULL,
    allow_outside_collabs bigint DEFAULT 1 NOT NULL,
    parent_id bigint,
    path text DEFAULT ''::text NOT NULL,
    storage_quota_bytes bigint DEFAULT 0 NOT NULL,
    secret_protection_mode text DEFAULT 'disabled'::text NOT NULL,
    CONSTRAINT orgs_secret_protection_mode_check CHECK ((secret_protection_mode = ANY (ARRAY['disabled'::text, 'monitor'::text, 'block'::text]))),
    CONSTRAINT orgs_storage_quota_bytes_check CHECK ((storage_quota_bytes >= 0))
);

CREATE TABLE users (
    id bigint NOT NULL,
    username citext NOT NULL,
    email citext NOT NULL,
    password_hash text NOT NULL,
    is_admin bigint DEFAULT 0 NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    totp_secret text DEFAULT ''::text NOT NULL,
    totp_enabled bigint DEFAULT 0 NOT NULL,
    email_verified_at text,
    last_login_at text,
    auth_source text DEFAULT 'local'::text NOT NULL,
    deleted_at text DEFAULT ''::text NOT NULL,
    quota_bytes bigint DEFAULT 0 NOT NULL,
    retired_at text DEFAULT ''::text NOT NULL
);

CREATE VIEW namespace_workspaces AS
 WITH RECURSIVE org_roots(org_id, root_id) AS (
         SELECT orgs.id,
            orgs.id
           FROM orgs
          WHERE (orgs.parent_id IS NULL)
        UNION ALL
         SELECT child.id,
            org_roots.root_id
           FROM (orgs child
             JOIN org_roots ON ((child.parent_id = org_roots.org_id)))
        )
 SELECT ('personal:'::text || (users.id)::text) AS workspace_id,
    'personal'::text AS kind,
    users.id AS owner_id,
    users.id AS namespace_id
   FROM users
UNION ALL
 SELECT ('org:'::text || (org_roots.root_id)::text) AS workspace_id,
    'organization'::text AS kind,
    org_roots.root_id AS owner_id,
    org_roots.org_id AS namespace_id
   FROM org_roots;

CREATE TABLE notif_prefs (
    user_id bigint NOT NULL,
    pr_assigned bigint DEFAULT 1 NOT NULL,
    pr_review_request bigint DEFAULT 1 NOT NULL,
    pr_comment bigint DEFAULT 1 NOT NULL,
    pr_merged bigint DEFAULT 1 NOT NULL,
    issue_assigned bigint DEFAULT 1 NOT NULL,
    issue_comment bigint DEFAULT 1 NOT NULL,
    issue_closed bigint DEFAULT 0 NOT NULL,
    push bigint DEFAULT 0 NOT NULL,
    ci_failed bigint DEFAULT 1 NOT NULL,
    ci_succeeded bigint DEFAULT 0 NOT NULL,
    digest_cadence text DEFAULT 'off'::text NOT NULL,
    updated_at text NOT NULL
);

CREATE TABLE notifications (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    repo_id bigint,
    kind text NOT NULL,
    summary text NOT NULL,
    url text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    read_at text,
    mail_due_ms BIGINT,
    mail_attempts BIGINT NOT NULL DEFAULT 0,
    mail_status TEXT NOT NULL DEFAULT 'off',
    mail_actor_id BIGINT,
    mail_digest_ms BIGINT
);

CREATE SEQUENCE notifications_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE notifications_id_seq OWNED BY notifications.id;

CREATE TABLE npm_dist_tags (
    package_id bigint NOT NULL,
    tag text NOT NULL,
    version text NOT NULL
);

CREATE TABLE org_members (
    org_id bigint NOT NULL,
    user_id bigint NOT NULL,
    role text DEFAULT 'member'::text NOT NULL,
    created_at text NOT NULL
);

CREATE TABLE organization_ci_attempts (
    id bigint NOT NULL,
    org_id bigint NOT NULL,
    repo_id bigint NOT NULL,
    pipeline_id bigint NOT NULL,
    job_id bigint NOT NULL,
    executor text NOT NULL,
    started_ms bigint NOT NULL,
    lease_until_ms bigint,
    finished_ms bigint,
    outcome text DEFAULT ''::text NOT NULL,
    CONSTRAINT organization_ci_attempts_check CHECK ((finished_ms >= started_ms)),
    CONSTRAINT organization_ci_attempts_executor_check CHECK ((executor = ANY (ARRAY['local'::text, 'runner'::text])))
);

CREATE SEQUENCE organization_ci_attempts_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE organization_ci_attempts_id_seq OWNED BY organization_ci_attempts.id;

CREATE TABLE organization_storage_samples (
    org_id bigint NOT NULL,
    day_ms bigint NOT NULL,
    observed_ms bigint NOT NULL,
    quota_bytes bigint NOT NULL,
    git_bytes bigint NOT NULL,
    lfs_bytes bigint NOT NULL,
    release_bytes bigint NOT NULL,
    artifact_bytes bigint NOT NULL,
    cache_bytes bigint NOT NULL,
    package_bytes bigint NOT NULL,
    reserved_bytes bigint NOT NULL
);

CREATE TABLE organization_usage_state (
    id integer NOT NULL,
    tracked_since_ms bigint NOT NULL,
    CONSTRAINT organization_usage_state_id_check CHECK ((id = 1))
);

CREATE TABLE organization_usage_statements (
    org_id bigint NOT NULL,
    month text NOT NULL,
    statement text NOT NULL
);

CREATE SEQUENCE orgs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE orgs_id_seq OWNED BY orgs.id;

CREATE TABLE package_blobs (
    digest text NOT NULL,
    size bigint NOT NULL,
    media_type text DEFAULT ''::text NOT NULL,
    refcount bigint DEFAULT 1 NOT NULL,
    created_at text NOT NULL
);

CREATE TABLE package_uploaded_blobs (
    package_id bigint NOT NULL,
    digest text NOT NULL,
    uploaded_at text NOT NULL
);

CREATE TABLE package_uploads (
    uuid text NOT NULL,
    package_id bigint,
    registry text NOT NULL,
    started_at text NOT NULL,
    bytes_written bigint DEFAULT 0 NOT NULL,
    actor_id bigint
);

CREATE TABLE package_version_blobs (
    version_id bigint NOT NULL,
    digest text NOT NULL,
    kind text NOT NULL,
    CONSTRAINT package_version_blobs_kind_check CHECK ((kind = ANY (ARRAY['blob'::text, 'manifest'::text])))
);

CREATE TABLE package_versions (
    id bigint NOT NULL,
    package_id bigint NOT NULL,
    version text NOT NULL,
    digest text DEFAULT ''::text NOT NULL,
    size bigint DEFAULT 0 NOT NULL,
    metadata text DEFAULT ''::text NOT NULL,
    uploaded_by bigint,
    uploaded_at text NOT NULL,
    oci_scoped integer DEFAULT 0 NOT NULL
);

CREATE SEQUENCE package_versions_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE package_versions_id_seq OWNED BY package_versions.id;

CREATE TABLE packages (
    id bigint NOT NULL,
    owner_id bigint,
    owner_login text NOT NULL,
    registry text NOT NULL,
    scope text DEFAULT ''::text NOT NULL,
    name text NOT NULL,
    visibility text DEFAULT 'private'::text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    deleted_at text DEFAULT ''::text NOT NULL,
    org_id bigint,
    CONSTRAINT packages_check CHECK (((owner_id IS NULL) <> (org_id IS NULL)))
);

CREATE SEQUENCE packages_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE packages_id_seq OWNED BY packages.id;

CREATE TABLE passkey_user_handles (
    user_id bigint NOT NULL,
    handle text NOT NULL
);

CREATE TABLE password_resets (
    token text NOT NULL,
    user_id bigint NOT NULL,
    created_at text NOT NULL,
    expires_at text NOT NULL,
    used_at text
);

CREATE TABLE pipeline_diagnoses (
    id bigint NOT NULL,
    pipeline_id bigint NOT NULL,
    job_id bigint,
    body text NOT NULL,
    model text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL
);

CREATE SEQUENCE pipeline_diagnoses_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE pipeline_diagnoses_id_seq OWNED BY pipeline_diagnoses.id;

CREATE TABLE pipelines (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    commit_sha text NOT NULL,
    ref text NOT NULL,
    workflow text DEFAULT 'workflow.yaml'::text NOT NULL,
    status text DEFAULT 'pending'::text NOT NULL,
    trigger text DEFAULT 'push'::text NOT NULL,
    created_at text NOT NULL,
    started_at text,
    finished_at text,
    dispatch_ready integer DEFAULT 0 NOT NULL,
    dispatch_token text DEFAULT ''::text NOT NULL,
    dispatch_until bigint DEFAULT 0 NOT NULL,
    push_event_key text,
    workflow_sha text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE pipelines_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE pipelines_id_seq OWNED BY pipelines.id;

CREATE TABLE pr_comments (
    id bigint NOT NULL,
    pr_id bigint NOT NULL,
    author_id bigint NOT NULL,
    body text NOT NULL,
    created_at text NOT NULL,
    github_key TEXT,
    github_author TEXT
);

CREATE SEQUENCE pr_comments_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE pr_comments_id_seq OWNED BY pr_comments.id;

CREATE TABLE pr_labels (
    pr_id bigint NOT NULL,
    label_id bigint NOT NULL
);

CREATE TABLE pr_review_comments (
    id bigint NOT NULL,
    pr_id bigint NOT NULL,
    author_id bigint NOT NULL,
    file text NOT NULL,
    line bigint NOT NULL,
    side text DEFAULT 'new'::text NOT NULL,
    body text NOT NULL,
    created_at text NOT NULL,
    start_line bigint DEFAULT 0 NOT NULL,
    review_id bigint,
    resolved_at text,
    resolved_by bigint,
    head_sha text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE pr_review_comments_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE pr_review_comments_id_seq OWNED BY pr_review_comments.id;

CREATE TABLE pr_review_dismissals (
    id bigint NOT NULL,
    pr_id bigint NOT NULL,
    reviewer_id bigint NOT NULL,
    dismissed_by bigint,
    previous_state text NOT NULL,
    reason text DEFAULT ''::text NOT NULL,
    dismissed_at text NOT NULL
);

CREATE SEQUENCE pr_review_dismissals_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE pr_review_dismissals_id_seq OWNED BY pr_review_dismissals.id;

CREATE TABLE pr_reviewers (
    pr_id bigint NOT NULL,
    user_id bigint NOT NULL,
    state text DEFAULT 'pending'::text NOT NULL,
    requested_at text NOT NULL,
    decided_at text,
    required_by_codeowners bigint DEFAULT 0 NOT NULL,
    head_sha_when_decided text DEFAULT ''::text NOT NULL
);

CREATE TABLE pr_reviews (
    id bigint NOT NULL,
    pr_id bigint NOT NULL,
    author_id bigint NOT NULL,
    verdict text NOT NULL,
    body text DEFAULT ''::text NOT NULL,
    head_sha text DEFAULT ''::text NOT NULL,
    submitted_at text NOT NULL,
    CONSTRAINT pr_reviews_verdict_check CHECK ((verdict = ANY (ARRAY['approve'::text, 'request_changes'::text, 'comment'::text])))
);

CREATE SEQUENCE pr_reviews_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE pr_reviews_id_seq OWNED BY pr_reviews.id;

CREATE TABLE pull_requests (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    number bigint NOT NULL,
    title text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    source_branch text NOT NULL,
    target_branch text NOT NULL,
    state text DEFAULT 'open'::text NOT NULL,
    author_id bigint NOT NULL,
    merge_commit text,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    closed_at text,
    milestone_id bigint,
    is_draft bigint DEFAULT 0 NOT NULL,
    source_repo_id bigint,
    auto_merge_enabled bigint DEFAULT 0 NOT NULL,
    auto_merge_style text DEFAULT ''::text NOT NULL,
    auto_merge_by bigint,
    auto_merge_title text DEFAULT ''::text NOT NULL,
    auto_merge_body text DEFAULT ''::text NOT NULL,
    auto_merge_armed_at text,
    auto_merge_armed_head_sha text DEFAULT ''::text NOT NULL,
    merge_event_id text DEFAULT ''::text NOT NULL,
    github_key TEXT,
    github_author TEXT,
    github_base_sha TEXT,
    github_head_sha TEXT
);

CREATE SEQUENCE pull_requests_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE pull_requests_id_seq OWNED BY pull_requests.id;

CREATE TABLE push_mirror_event_receipts (
    repo_id bigint NOT NULL,
    event_id text NOT NULL
);

CREATE TABLE reactions (
    id bigint NOT NULL,
    target_kind text NOT NULL,
    target_id bigint NOT NULL,
    user_id bigint NOT NULL,
    emoji text NOT NULL,
    created_at text NOT NULL
);

CREATE SEQUENCE reactions_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE reactions_id_seq OWNED BY reactions.id;

CREATE TABLE registry_scrub_checkpoint (
    id bigint NOT NULL,
    last_digest text DEFAULT ''::text NOT NULL,
    CONSTRAINT registry_scrub_checkpoint_id_check CHECK ((id = 1))
);

CREATE TABLE registry_tokens (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    token_hash text NOT NULL,
    name text NOT NULL,
    scope text DEFAULT 'read:packages,write:packages'::text NOT NULL,
    last_used_at text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    expires_at text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE registry_tokens_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE registry_tokens_id_seq OWNED BY registry_tokens.id;

CREATE TABLE release_asset_deletions (
    id bigint NOT NULL,
    release_id bigint NOT NULL,
    storage_path text NOT NULL,
    retry_at bigint DEFAULT 0 NOT NULL
);

CREATE SEQUENCE release_asset_deletions_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE release_asset_deletions_id_seq OWNED BY release_asset_deletions.id;

CREATE TABLE release_assets (
    id bigint NOT NULL,
    release_id bigint NOT NULL,
    name text NOT NULL,
    size_bytes bigint NOT NULL,
    content_type text DEFAULT 'application/octet-stream'::text NOT NULL,
    storage_path text NOT NULL,
    download_count bigint DEFAULT 0 NOT NULL,
    created_at text NOT NULL
);

CREATE SEQUENCE release_assets_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE release_assets_id_seq OWNED BY release_assets.id;

CREATE TABLE releases (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    tag text NOT NULL,
    name text NOT NULL,
    body text DEFAULT ''::text NOT NULL,
    is_draft bigint DEFAULT 0 NOT NULL,
    is_prerelease bigint DEFAULT 0 NOT NULL,
    author_id bigint NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    github_key TEXT,
    github_author TEXT
);

CREATE SEQUENCE releases_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE releases_id_seq OWNED BY releases.id;

CREATE TABLE repo_collaborators (
    repo_id bigint NOT NULL,
    user_id bigint NOT NULL,
    perm text DEFAULT 'write'::text NOT NULL,
    created_at text NOT NULL
);

CREATE TABLE repo_contributors (
    repo_id bigint NOT NULL,
    email text NOT NULL,
    name text NOT NULL,
    user_id bigint,
    commits bigint DEFAULT 0 NOT NULL,
    last_seen text NOT NULL
);

CREATE TABLE repo_counters (
    repo_id bigint NOT NULL,
    next_pr bigint DEFAULT 1 NOT NULL,
    next_issue bigint DEFAULT 1 NOT NULL
);

CREATE TABLE repo_health (
    repo_id bigint NOT NULL,
    last_fsck_at text DEFAULT ''::text NOT NULL,
    last_fsck_ok bigint DEFAULT 1 NOT NULL,
    last_fsck_msg text DEFAULT ''::text NOT NULL,
    last_scrub_at text DEFAULT ''::text NOT NULL,
    needs_attention bigint DEFAULT 0 NOT NULL
);

CREATE TABLE repo_push_mirrors (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    url text NOT NULL,
    username text DEFAULT ''::text NOT NULL,
    credential text DEFAULT ''::text NOT NULL,
    enabled integer DEFAULT 1 NOT NULL,
    prune_deleted integer DEFAULT 0 NOT NULL,
    overwrite_diverged integer DEFAULT 0 NOT NULL,
    status text DEFAULT 'pending'::text NOT NULL,
    last_error text DEFAULT ''::text NOT NULL,
    last_started_at text DEFAULT ''::text NOT NULL,
    last_success_at text DEFAULT ''::text NOT NULL,
    due_at_ms bigint DEFAULT 0 NOT NULL,
    requested_generation bigint DEFAULT 1 NOT NULL,
    completed_generation bigint DEFAULT 0 NOT NULL,
    failures integer DEFAULT 0 NOT NULL,
    last_push_event text DEFAULT ''::text NOT NULL,
    synced_refs text DEFAULT '{}'::text NOT NULL
);

ALTER TABLE repo_push_mirrors ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY (
    SEQUENCE NAME repo_push_mirrors_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);

CREATE TABLE repo_secret_protection (
    repo_id bigint NOT NULL,
    mode text NOT NULL,
    CONSTRAINT repo_secret_protection_mode_check CHECK ((mode = ANY (ARRAY['monitor'::text, 'block'::text])))
);

CREATE TABLE repo_topics (
    repo_id bigint NOT NULL,
    topic text NOT NULL
);

CREATE TABLE repos (
    id bigint NOT NULL,
    owner_id bigint NOT NULL,
    name text NOT NULL,
    description text DEFAULT ''::text NOT NULL,
    is_private bigint DEFAULT 1 NOT NULL,
    default_branch text DEFAULT 'main'::text NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    is_archived bigint DEFAULT 0 NOT NULL,
    parent_id bigint,
    wiki_enabled bigint DEFAULT 1 NOT NULL,
    org_id bigint,
    license_spdx text DEFAULT ''::text NOT NULL,
    license_path text DEFAULT ''::text NOT NULL,
    deleted_at text DEFAULT ''::text NOT NULL,
    size_bytes bigint DEFAULT 0 NOT NULL,
    quota_bytes bigint DEFAULT 0 NOT NULL
);

CREATE SEQUENCE repos_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE repos_id_seq OWNED BY repos.id;

CREATE TABLE repository_import_batches (
    id text NOT NULL,
    lease_until bigint NOT NULL
);

CREATE VIEW repository_workspaces AS
 SELECT r.id AS repo_id,
    ('personal:'::text || (r.owner_id)::text) AS workspace_id,
    'personal'::text AS kind,
    r.owner_id
   FROM repos r
  WHERE (r.org_id IS NULL)
UNION ALL
 SELECT r.id AS repo_id,
    n.workspace_id,
    n.kind,
    n.owner_id
   FROM (repos r
     JOIN namespace_workspaces n ON (((n.kind = 'organization'::text) AND (n.namespace_id = r.org_id))));

CREATE TABLE runners (
    id bigint NOT NULL,
    repo_id bigint,
    org_id bigint,
    name text NOT NULL,
    token_hash text NOT NULL,
    labels text DEFAULT ''::text NOT NULL,
    last_seen text,
    disabled_reason text,
    created_at text NOT NULL,
    executor text DEFAULT 'external'::text NOT NULL,
    CONSTRAINT runners_executor_check CHECK ((executor = ANY (ARRAY['external'::text, 'docker'::text, 'shell'::text])))
);

CREATE SEQUENCE runners_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE runners_id_seq OWNED BY runners.id;

CREATE TABLE saml_login_state (
    provider text NOT NULL,
    kind text NOT NULL,
    state_id text NOT NULL,
    expires_at bigint NOT NULL,
    return_to text DEFAULT ''::text NOT NULL,
    link_token text DEFAULT ''::text NOT NULL,
    CONSTRAINT saml_login_state_kind_check CHECK ((kind = ANY (ARRAY['request'::text, 'assertion'::text])))
);

CREATE TABLE sast_reports (
    job_id bigint NOT NULL,
    attempt_token_hash text NOT NULL,
    content_digest text NOT NULL,
    scanner text NOT NULL,
    scanned_files bigint NOT NULL,
    complete bigint NOT NULL,
    finding_count bigint NOT NULL,
    findings text NOT NULL,
    created_at text NOT NULL,
    CONSTRAINT sast_reports_check CHECK (((complete = ANY (ARRAY[(0)::bigint, (1)::bigint])) AND ((complete = 0) OR (scanned_files > 0)))),
    CONSTRAINT sast_reports_finding_count_check CHECK ((finding_count >= 0)),
    CONSTRAINT sast_reports_scanned_files_check CHECK ((scanned_files >= 0))
);

CREATE TABLE saved_replies (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    title text NOT NULL,
    body text NOT NULL,
    created_at text NOT NULL
);

CREATE SEQUENCE saved_replies_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE saved_replies_id_seq OWNED BY saved_replies.id;

CREATE TABLE scheduled_runs (
    repo_id bigint NOT NULL,
    schedule text NOT NULL,
    last_at text NOT NULL
);

CREATE VIEW searchable_entities AS
 SELECT 'repo'::text AS kind,
    r.id,
    (((COALESCE(o.name, u.username))::text || '/'::text) || r.name) AS name,
    r.description
   FROM ((repos r
     JOIN users u ON ((u.id = r.owner_id)))
     LEFT JOIN orgs o ON ((o.id = r.org_id)))
  WHERE (r.deleted_at = ''::text)
UNION ALL
 SELECT 'user'::text AS kind,
    users.id,
    (users.username)::text AS name,
    ''::text AS description
   FROM users
  WHERE ((users.deleted_at = ''::text) AND (users.retired_at = ''::text));

CREATE TABLE secret_history_findings (
    repo_id bigint NOT NULL,
    generation bigint NOT NULL,
    object_id text NOT NULL,
    rule text NOT NULL,
    kind text NOT NULL,
    line bigint NOT NULL
);

CREATE TABLE secret_history_scans (
    repo_id bigint NOT NULL,
    generation bigint DEFAULT 1 NOT NULL,
    actor_id bigint,
    status text NOT NULL,
    total_objects bigint DEFAULT 0 NOT NULL,
    checked_objects bigint DEFAULT 0 NOT NULL,
    skipped_objects bigint DEFAULT 0 NOT NULL,
    finding_count bigint DEFAULT 0 NOT NULL,
    reason text DEFAULT ''::text NOT NULL,
    requested_at text NOT NULL,
    updated_at text NOT NULL,
    snapshot_at text DEFAULT ''::text NOT NULL,
    finished_at text DEFAULT ''::text NOT NULL,
    cleanup_pending bigint DEFAULT 0 NOT NULL,
    CONSTRAINT secret_history_scans_cleanup_pending_check CHECK ((cleanup_pending = ANY (ARRAY[(0)::bigint, (1)::bigint]))),
    CONSTRAINT secret_history_scans_status_check CHECK ((status = ANY (ARRAY['queued'::text, 'running'::text, 'complete'::text, 'partial'::text, 'failed'::text, 'canceled'::text])))
);

CREATE TABLE sessions (
    token text NOT NULL,
    user_id bigint NOT NULL,
    created_at text NOT NULL,
    expires_at text NOT NULL,
    last_seen_at text,
    ip text DEFAULT ''::text NOT NULL,
    user_agent text DEFAULT ''::text NOT NULL
);

CREATE TABLE site_settings (
    id bigint NOT NULL,
    maintenance bigint DEFAULT 0 NOT NULL,
    maintenance_msg text DEFAULT 'The site is undergoing maintenance.'::text NOT NULL,
    updated_at text NOT NULL,
    allow_registration bigint DEFAULT 0 NOT NULL,
    default_repo_private bigint DEFAULT 1 NOT NULL,
    site_name text DEFAULT ''::text NOT NULL,
    require_2fa_global bigint DEFAULT 0 NOT NULL,
    backup_encrypted bigint DEFAULT 0 NOT NULL,
    smtp_config TEXT NOT NULL DEFAULT '',
    smtp_revision BIGINT NOT NULL DEFAULT 0,
    CONSTRAINT site_settings_id_check CHECK ((id = 1))
);

CREATE TABLE ssh_keys (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    title text NOT NULL,
    fingerprint text NOT NULL,
    public_key text NOT NULL,
    created_at text NOT NULL,
    last_used_at text
);

CREATE SEQUENCE ssh_keys_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE ssh_keys_id_seq OWNED BY ssh_keys.id;

CREATE TABLE sso_providers (
    id bigint NOT NULL,
    kind text NOT NULL,
    name text NOT NULL,
    display_name text DEFAULT ''::text NOT NULL,
    config_blob bytea NOT NULL,
    is_encrypted bigint DEFAULT 0 NOT NULL,
    created_at text NOT NULL,
    updated_at text NOT NULL,
    revision text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE sso_providers_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE sso_providers_id_seq OWNED BY sso_providers.id;

CREATE TABLE sso_subject_owners (
    kind text NOT NULL,
    issuer text NOT NULL,
    subject text NOT NULL,
    user_id bigint NOT NULL
);

CREATE TABLE stars (
    user_id bigint NOT NULL,
    repo_id bigint NOT NULL,
    created_at text NOT NULL
);

CREATE TABLE storage_jobs (
    id bigint NOT NULL,
    kind text NOT NULL,
    started_at text NOT NULL,
    finished_at text DEFAULT ''::text NOT NULL,
    status text DEFAULT 'running'::text NOT NULL,
    items_seen bigint DEFAULT 0 NOT NULL,
    items_acted bigint DEFAULT 0 NOT NULL,
    notes text DEFAULT ''::text NOT NULL
);

CREATE SEQUENCE storage_jobs_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE storage_jobs_id_seq OWNED BY storage_jobs.id;

CREATE TABLE storage_upload_reservations (
    id text NOT NULL,
    repo_id bigint NOT NULL,
    org_id bigint NOT NULL,
    size_bytes bigint NOT NULL,
    expires_at bigint NOT NULL,
    CONSTRAINT storage_upload_reservations_size_bytes_check CHECK ((size_bytes >= 0))
);

CREATE TABLE tag_protections (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    pattern text NOT NULL,
    allowed_to_create text NOT NULL,
    created_at text NOT NULL,
    CONSTRAINT tag_protections_allowed_to_create_check CHECK ((allowed_to_create = ANY (ARRAY['administrators'::text, 'writers'::text, 'nobody'::text])))
);

CREATE SEQUENCE tag_protections_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE tag_protections_id_seq OWNED BY tag_protections.id;

CREATE TABLE tokens (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    name text NOT NULL,
    token_hash text NOT NULL,
    scopes text DEFAULT 'repo'::text NOT NULL,
    created_at text NOT NULL,
    last_used_at text,
    expires_at bigint
);

CREATE SEQUENCE tokens_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE tokens_id_seq OWNED BY tokens.id;

CREATE TABLE totp_recovery_codes (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    code_hash text NOT NULL,
    used_at text,
    created_at text NOT NULL
);

CREATE SEQUENCE totp_recovery_codes_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE totp_recovery_codes_id_seq OWNED BY totp_recovery_codes.id;

CREATE TABLE user_passkeys (
    id bigint NOT NULL,
    user_id bigint NOT NULL,
    rp_id text NOT NULL,
    credential_id text NOT NULL,
    name text NOT NULL,
    credential text NOT NULL,
    revision bigint DEFAULT 0 NOT NULL,
    created_at text NOT NULL,
    last_used_at text DEFAULT ''::text NOT NULL
);

ALTER TABLE user_passkeys ALTER COLUMN id ADD GENERATED BY DEFAULT AS IDENTITY (
    SEQUENCE NAME user_passkeys_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1
);

CREATE SEQUENCE users_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE users_id_seq OWNED BY users.id;

CREATE TABLE watches (
    user_id bigint NOT NULL,
    repo_id bigint NOT NULL,
    created_at text NOT NULL
);

CREATE TABLE webhook_deliveries (
    id bigint NOT NULL,
    webhook_id bigint NOT NULL,
    repo_id bigint NOT NULL,
    event text NOT NULL,
    payload text NOT NULL,
    status text DEFAULT 'pending'::text NOT NULL,
    attempts bigint DEFAULT 0 NOT NULL,
    attempt_max bigint DEFAULT 5 NOT NULL,
    next_run_at text NOT NULL,
    last_status bigint DEFAULT 0 NOT NULL,
    last_error text DEFAULT ''::text NOT NULL,
    created_at text NOT NULL,
    finished_at text,
    lease_token text DEFAULT ''::text NOT NULL,
    lease_until_ms bigint DEFAULT 0 NOT NULL,
    push_event_key text
);

CREATE SEQUENCE webhook_deliveries_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE webhook_deliveries_id_seq OWNED BY webhook_deliveries.id;

CREATE TABLE webhooks (
    id bigint NOT NULL,
    repo_id bigint NOT NULL,
    url text NOT NULL,
    secret text DEFAULT ''::text NOT NULL,
    events text DEFAULT 'push,pr,issue,pipeline'::text NOT NULL,
    active bigint DEFAULT 1 NOT NULL,
    created_at text NOT NULL,
    last_status bigint DEFAULT 0 NOT NULL,
    last_at text,
    transformer text DEFAULT 'raw'::text NOT NULL
);

CREATE SEQUENCE webhooks_id_seq
    START WITH 1
    INCREMENT BY 1
    NO MINVALUE
    NO MAXVALUE
    CACHE 1;

ALTER SEQUENCE webhooks_id_seq OWNED BY webhooks.id;

ALTER TABLE ONLY activity_log ALTER COLUMN id SET DEFAULT nextval('activity_log_id_seq'::regclass);

ALTER TABLE ONLY alert_deliveries ALTER COLUMN id SET DEFAULT nextval('alert_deliveries_id_seq'::regclass);

ALTER TABLE ONLY alerts ALTER COLUMN id SET DEFAULT nextval('alerts_id_seq'::regclass);

ALTER TABLE ONLY audit_events ALTER COLUMN id SET DEFAULT nextval('audit_events_id_seq'::regclass);

ALTER TABLE ONLY audit_sink_deliveries ALTER COLUMN id SET DEFAULT nextval('audit_sink_deliveries_id_seq'::regclass);

ALTER TABLE ONLY audit_sinks ALTER COLUMN id SET DEFAULT nextval('audit_sinks_id_seq'::regclass);

ALTER TABLE ONLY backup_mirror_runs ALTER COLUMN id SET DEFAULT nextval('backup_mirror_runs_id_seq'::regclass);

ALTER TABLE ONLY branch_protections ALTER COLUMN id SET DEFAULT nextval('branch_protections_id_seq'::regclass);

ALTER TABLE ONLY ci_artifacts ALTER COLUMN id SET DEFAULT nextval('ci_artifacts_id_seq'::regclass);

ALTER TABLE ONLY ci_cache ALTER COLUMN id SET DEFAULT nextval('ci_cache_id_seq'::regclass);

ALTER TABLE ONLY ci_secrets ALTER COLUMN id SET DEFAULT nextval('ci_secrets_id_seq'::regclass);

ALTER TABLE ONLY code_embeddings ALTER COLUMN id SET DEFAULT nextval('code_embeddings_id_seq'::regclass);

ALTER TABLE ONLY deployments ALTER COLUMN id SET DEFAULT nextval('deployments_id_seq'::regclass);

ALTER TABLE ONLY environments ALTER COLUMN id SET DEFAULT nextval('environments_id_seq'::regclass);

ALTER TABLE ONLY gpg_keys ALTER COLUMN id SET DEFAULT nextval('gpg_keys_id_seq'::regclass);

ALTER TABLE ONLY identities ALTER COLUMN id SET DEFAULT nextval('identities_id_seq'::regclass);

ALTER TABLE ONLY imports ALTER COLUMN id SET DEFAULT nextval('imports_id_seq'::regclass);

ALTER TABLE ONLY issue_board_cards ALTER COLUMN id SET DEFAULT nextval('issue_board_cards_id_seq'::regclass);

ALTER TABLE ONLY issue_board_columns ALTER COLUMN id SET DEFAULT nextval('issue_board_columns_id_seq'::regclass);

ALTER TABLE ONLY issue_boards ALTER COLUMN id SET DEFAULT nextval('issue_boards_id_seq'::regclass);

ALTER TABLE ONLY issue_comments ALTER COLUMN id SET DEFAULT nextval('issue_comments_id_seq'::regclass);

ALTER TABLE ONLY issues ALTER COLUMN id SET DEFAULT nextval('issues_id_seq'::regclass);

ALTER TABLE ONLY jobs ALTER COLUMN id SET DEFAULT nextval('jobs_id_seq'::regclass);

ALTER TABLE ONLY labels ALTER COLUMN id SET DEFAULT nextval('labels_id_seq'::regclass);

ALTER TABLE ONLY lfs_objects ALTER COLUMN id SET DEFAULT nextval('lfs_objects_id_seq'::regclass);

ALTER TABLE ONLY login_history ALTER COLUMN id SET DEFAULT nextval('login_history_id_seq'::regclass);

ALTER TABLE ONLY merge_queue_entries ALTER COLUMN id SET DEFAULT nextval('merge_queue_entries_id_seq'::regclass);

ALTER TABLE ONLY milestones ALTER COLUMN id SET DEFAULT nextval('milestones_id_seq'::regclass);

ALTER TABLE ONLY notifications ALTER COLUMN id SET DEFAULT nextval('notifications_id_seq'::regclass);

ALTER TABLE ONLY organization_ci_attempts ALTER COLUMN id SET DEFAULT nextval('organization_ci_attempts_id_seq'::regclass);

ALTER TABLE ONLY orgs ALTER COLUMN id SET DEFAULT nextval('orgs_id_seq'::regclass);

ALTER TABLE ONLY package_versions ALTER COLUMN id SET DEFAULT nextval('package_versions_id_seq'::regclass);

ALTER TABLE ONLY packages ALTER COLUMN id SET DEFAULT nextval('packages_id_seq'::regclass);

ALTER TABLE ONLY pipeline_diagnoses ALTER COLUMN id SET DEFAULT nextval('pipeline_diagnoses_id_seq'::regclass);

ALTER TABLE ONLY pipelines ALTER COLUMN id SET DEFAULT nextval('pipelines_id_seq'::regclass);

ALTER TABLE ONLY pr_comments ALTER COLUMN id SET DEFAULT nextval('pr_comments_id_seq'::regclass);

ALTER TABLE ONLY pr_review_comments ALTER COLUMN id SET DEFAULT nextval('pr_review_comments_id_seq'::regclass);

ALTER TABLE ONLY pr_review_dismissals ALTER COLUMN id SET DEFAULT nextval('pr_review_dismissals_id_seq'::regclass);

ALTER TABLE ONLY pr_reviews ALTER COLUMN id SET DEFAULT nextval('pr_reviews_id_seq'::regclass);

ALTER TABLE ONLY pull_requests ALTER COLUMN id SET DEFAULT nextval('pull_requests_id_seq'::regclass);

ALTER TABLE ONLY reactions ALTER COLUMN id SET DEFAULT nextval('reactions_id_seq'::regclass);

ALTER TABLE ONLY registry_tokens ALTER COLUMN id SET DEFAULT nextval('registry_tokens_id_seq'::regclass);

ALTER TABLE ONLY release_asset_deletions ALTER COLUMN id SET DEFAULT nextval('release_asset_deletions_id_seq'::regclass);

ALTER TABLE ONLY release_assets ALTER COLUMN id SET DEFAULT nextval('release_assets_id_seq'::regclass);

ALTER TABLE ONLY releases ALTER COLUMN id SET DEFAULT nextval('releases_id_seq'::regclass);

ALTER TABLE ONLY repos ALTER COLUMN id SET DEFAULT nextval('repos_id_seq'::regclass);

ALTER TABLE ONLY runners ALTER COLUMN id SET DEFAULT nextval('runners_id_seq'::regclass);

ALTER TABLE ONLY saved_replies ALTER COLUMN id SET DEFAULT nextval('saved_replies_id_seq'::regclass);

ALTER TABLE ONLY ssh_keys ALTER COLUMN id SET DEFAULT nextval('ssh_keys_id_seq'::regclass);

ALTER TABLE ONLY sso_providers ALTER COLUMN id SET DEFAULT nextval('sso_providers_id_seq'::regclass);

ALTER TABLE ONLY storage_jobs ALTER COLUMN id SET DEFAULT nextval('storage_jobs_id_seq'::regclass);

ALTER TABLE ONLY tag_protections ALTER COLUMN id SET DEFAULT nextval('tag_protections_id_seq'::regclass);

ALTER TABLE ONLY tokens ALTER COLUMN id SET DEFAULT nextval('tokens_id_seq'::regclass);

ALTER TABLE ONLY totp_recovery_codes ALTER COLUMN id SET DEFAULT nextval('totp_recovery_codes_id_seq'::regclass);

ALTER TABLE ONLY users ALTER COLUMN id SET DEFAULT nextval('users_id_seq'::regclass);

ALTER TABLE ONLY webhook_deliveries ALTER COLUMN id SET DEFAULT nextval('webhook_deliveries_id_seq'::regclass);

ALTER TABLE ONLY webhooks ALTER COLUMN id SET DEFAULT nextval('webhooks_id_seq'::regclass);

-- Primary keys and unique constraints

ALTER TABLE ONLY account_namespace_claims
    ADD CONSTRAINT account_namespace_claims_pkey PRIMARY KEY (name);

ALTER TABLE ONLY activity_log
    ADD CONSTRAINT activity_log_pkey PRIMARY KEY (id);

ALTER TABLE ONLY alert_deliveries
    ADD CONSTRAINT alert_deliveries_pkey PRIMARY KEY (id);

ALTER TABLE ONLY alert_evaluator
    ADD CONSTRAINT alert_evaluator_pkey PRIMARY KEY (id);

ALTER TABLE ONLY alerts
    ADD CONSTRAINT alerts_name_key UNIQUE (name);

ALTER TABLE ONLY alerts
    ADD CONSTRAINT alerts_pkey PRIMARY KEY (id);

ALTER TABLE ONLY audit_events
    ADD CONSTRAINT audit_events_pkey PRIMARY KEY (id);

ALTER TABLE ONLY audit_sink_deliveries
    ADD CONSTRAINT audit_sink_deliveries_pkey PRIMARY KEY (id);

ALTER TABLE ONLY audit_sink_deliveries
    ADD CONSTRAINT audit_sink_deliveries_sink_id_event_id_key UNIQUE (sink_id, event_id);

ALTER TABLE ONLY audit_sinks
    ADD CONSTRAINT audit_sinks_pkey PRIMARY KEY (id);

ALTER TABLE ONLY auth_challenges
    ADD CONSTRAINT auth_challenges_kind_binding_key UNIQUE (kind, binding);

ALTER TABLE ONLY auth_challenges
    ADD CONSTRAINT auth_challenges_pkey PRIMARY KEY (token_hash);

ALTER TABLE ONLY backup_mirror_runs
    ADD CONSTRAINT backup_mirror_runs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY branch_protections
    ADD CONSTRAINT branch_protections_pkey PRIMARY KEY (id);

ALTER TABLE ONLY branch_protections
    ADD CONSTRAINT branch_protections_repo_id_pattern_key UNIQUE (repo_id, pattern);

ALTER TABLE ONLY ci_artifact_deletions
    ADD CONSTRAINT ci_artifact_deletions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY ci_artifact_deletions
    ADD CONSTRAINT ci_artifact_deletions_storage_path_key UNIQUE (storage_path);

ALTER TABLE ONLY ci_artifact_pending_objects
    ADD CONSTRAINT ci_artifact_pending_objects_pkey PRIMARY KEY (upload_id);

ALTER TABLE ONLY ci_artifact_pending_objects
    ADD CONSTRAINT ci_artifact_pending_objects_storage_path_key UNIQUE (storage_path);

ALTER TABLE ONLY ci_artifacts
    ADD CONSTRAINT ci_artifacts_pkey PRIMARY KEY (id);

ALTER TABLE ONLY ci_cache_blob_deletions
    ADD CONSTRAINT ci_cache_blob_deletions_pkey PRIMARY KEY (blob_path);

ALTER TABLE ONLY ci_cache
    ADD CONSTRAINT ci_cache_pkey PRIMARY KEY (id);

ALTER TABLE ONLY ci_cache
    ADD CONSTRAINT ci_cache_repo_id_cache_key_version_hash_key UNIQUE (repo_id, cache_key, version_hash);

ALTER TABLE ONLY ci_schedule_checkpoints
    ADD CONSTRAINT ci_schedule_checkpoints_pkey PRIMARY KEY (repo_id, workflow);

ALTER TABLE ONLY ci_secrets
    ADD CONSTRAINT ci_secrets_pkey PRIMARY KEY (id);

ALTER TABLE ONLY ci_secrets
    ADD CONSTRAINT ci_secrets_repo_id_name_key UNIQUE (repo_id, name);

ALTER TABLE ONLY ci_workspace_dispatch
    ADD CONSTRAINT ci_workspace_dispatch_pkey PRIMARY KEY (workspace_id);

ALTER TABLE ONLY code_embeddings
    ADD CONSTRAINT code_embeddings_pkey PRIMARY KEY (id);

ALTER TABLE ONLY code_embeddings
    ADD CONSTRAINT code_embeddings_repo_id_file_path_key UNIQUE (repo_id, file_path);

ALTER TABLE ONLY commit_signatures
    ADD CONSTRAINT commit_signatures_pkey PRIMARY KEY (repo_id, commit_sha);

ALTER TABLE ONLY dependency_reports
    ADD CONSTRAINT dependency_reports_pkey PRIMARY KEY (job_id);

ALTER TABLE ONLY dependency_rescans
    ADD CONSTRAINT dependency_rescans_pkey PRIMARY KEY (job_id);

ALTER TABLE ONLY deployment_deliveries
    ADD CONSTRAINT deployment_deliveries_pkey PRIMARY KEY (deployment_id);

ALTER TABLE ONLY deployments
    ADD CONSTRAINT deployments_pkey PRIMARY KEY (id);

ALTER TABLE ONLY email_verifications
    ADD CONSTRAINT email_verifications_pkey PRIMARY KEY (token);

ALTER TABLE ONLY environments
    ADD CONSTRAINT environments_pkey PRIMARY KEY (id);

ALTER TABLE ONLY environments
    ADD CONSTRAINT environments_repo_id_name_key UNIQUE (repo_id, name);

ALTER TABLE ONLY gpg_key_issuers
    ADD CONSTRAINT gpg_key_issuers_pkey PRIMARY KEY (gpg_key_id, handle);

ALTER TABLE ONLY gpg_keys
    ADD CONSTRAINT gpg_keys_fingerprint_key UNIQUE (fingerprint);

ALTER TABLE ONLY gpg_keys
    ADD CONSTRAINT gpg_keys_pkey PRIMARY KEY (id);

ALTER TABLE ONLY group_merge_approvals
    ADD CONSTRAINT group_merge_approvals_pkey PRIMARY KEY (org_id, branch);

ALTER TABLE ONLY identities
    ADD CONSTRAINT identities_pkey PRIMARY KEY (id);

ALTER TABLE ONLY identities
    ADD CONSTRAINT identities_provider_sub_key UNIQUE (provider, sub);

ALTER TABLE ONLY imports
    ADD CONSTRAINT imports_pkey PRIMARY KEY (id);

ALTER TABLE ONLY issue_board_cards
    ADD CONSTRAINT issue_board_cards_board_id_issue_id_key UNIQUE (board_id, issue_id);

ALTER TABLE ONLY issue_board_cards
    ADD CONSTRAINT issue_board_cards_pkey PRIMARY KEY (id);

ALTER TABLE ONLY issue_board_columns
    ADD CONSTRAINT issue_board_columns_pkey PRIMARY KEY (id);

ALTER TABLE ONLY issue_boards
    ADD CONSTRAINT issue_boards_pkey PRIMARY KEY (id);

ALTER TABLE ONLY issue_boards
    ADD CONSTRAINT issue_boards_repo_id_name_key UNIQUE (repo_id, name);

ALTER TABLE ONLY issue_comments
    ADD CONSTRAINT issue_comments_pkey PRIMARY KEY (id);

ALTER TABLE ONLY issue_labels
    ADD CONSTRAINT issue_labels_pkey PRIMARY KEY (issue_id, label_id);

ALTER TABLE ONLY issues
    ADD CONSTRAINT issues_pkey PRIMARY KEY (id);

ALTER TABLE ONLY issues
    ADD CONSTRAINT issues_repo_id_number_key UNIQUE (repo_id, number);

ALTER TABLE ONLY job_logs
    ADD CONSTRAINT job_logs_pkey PRIMARY KEY (job_id, seq);

ALTER TABLE ONLY jobs
    ADD CONSTRAINT jobs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY labels
    ADD CONSTRAINT labels_pkey PRIMARY KEY (id);

ALTER TABLE ONLY labels
    ADD CONSTRAINT labels_repo_id_name_key UNIQUE (repo_id, name);

ALTER TABLE ONLY lfs_objects
    ADD CONSTRAINT lfs_objects_pkey PRIMARY KEY (id);

ALTER TABLE ONLY lfs_objects
    ADD CONSTRAINT lfs_objects_repo_id_oid_key UNIQUE (repo_id, oid);

ALTER TABLE ONLY login_history
    ADD CONSTRAINT login_history_pkey PRIMARY KEY (id);

ALTER TABLE ONLY merge_queue_entries
    ADD CONSTRAINT merge_queue_entries_pkey PRIMARY KEY (id);

ALTER TABLE ONLY merge_queue_settings
    ADD CONSTRAINT merge_queue_settings_pkey PRIMARY KEY (repo_id, branch);

ALTER TABLE ONLY milestones
    ADD CONSTRAINT milestones_pkey PRIMARY KEY (id);

ALTER TABLE ONLY milestones
    ADD CONSTRAINT milestones_repo_id_title_key UNIQUE (repo_id, title);

ALTER TABLE ONLY notif_prefs
    ADD CONSTRAINT notif_prefs_pkey PRIMARY KEY (user_id);

ALTER TABLE ONLY notifications
    ADD CONSTRAINT notifications_pkey PRIMARY KEY (id);

ALTER TABLE ONLY npm_dist_tags
    ADD CONSTRAINT npm_dist_tags_pkey PRIMARY KEY (package_id, tag);

ALTER TABLE ONLY org_members
    ADD CONSTRAINT org_members_pkey PRIMARY KEY (org_id, user_id);

ALTER TABLE ONLY organization_ci_attempts
    ADD CONSTRAINT organization_ci_attempts_pkey PRIMARY KEY (id);

ALTER TABLE ONLY organization_storage_samples
    ADD CONSTRAINT organization_storage_samples_pkey PRIMARY KEY (org_id, day_ms);

ALTER TABLE ONLY organization_usage_state
    ADD CONSTRAINT organization_usage_state_pkey PRIMARY KEY (id);

ALTER TABLE ONLY organization_usage_statements
    ADD CONSTRAINT organization_usage_statements_pkey PRIMARY KEY (org_id, month);

ALTER TABLE ONLY orgs
    ADD CONSTRAINT orgs_name_key UNIQUE (name);

ALTER TABLE ONLY orgs
    ADD CONSTRAINT orgs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY package_blobs
    ADD CONSTRAINT package_blobs_pkey PRIMARY KEY (digest);

ALTER TABLE ONLY package_uploaded_blobs
    ADD CONSTRAINT package_uploaded_blobs_pkey PRIMARY KEY (package_id, digest);

ALTER TABLE ONLY package_uploads
    ADD CONSTRAINT package_uploads_pkey PRIMARY KEY (uuid);

ALTER TABLE ONLY package_version_blobs
    ADD CONSTRAINT package_version_blobs_pkey PRIMARY KEY (version_id, digest, kind);

ALTER TABLE ONLY package_versions
    ADD CONSTRAINT package_versions_package_id_version_key UNIQUE (package_id, version);

ALTER TABLE ONLY package_versions
    ADD CONSTRAINT package_versions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY packages
    ADD CONSTRAINT packages_owner_login_registry_scope_name_key UNIQUE (owner_login, registry, scope, name);

ALTER TABLE ONLY packages
    ADD CONSTRAINT packages_pkey PRIMARY KEY (id);

ALTER TABLE ONLY passkey_user_handles
    ADD CONSTRAINT passkey_user_handles_handle_key UNIQUE (handle);

ALTER TABLE ONLY passkey_user_handles
    ADD CONSTRAINT passkey_user_handles_pkey PRIMARY KEY (user_id);

ALTER TABLE ONLY password_resets
    ADD CONSTRAINT password_resets_pkey PRIMARY KEY (token);

ALTER TABLE ONLY pipeline_diagnoses
    ADD CONSTRAINT pipeline_diagnoses_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pipelines
    ADD CONSTRAINT pipelines_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pr_comments
    ADD CONSTRAINT pr_comments_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pr_labels
    ADD CONSTRAINT pr_labels_pkey PRIMARY KEY (pr_id, label_id);

ALTER TABLE ONLY pr_review_comments
    ADD CONSTRAINT pr_review_comments_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pr_review_dismissals
    ADD CONSTRAINT pr_review_dismissals_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pr_reviewers
    ADD CONSTRAINT pr_reviewers_pkey PRIMARY KEY (pr_id, user_id);

ALTER TABLE ONLY pr_reviews
    ADD CONSTRAINT pr_reviews_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pull_requests
    ADD CONSTRAINT pull_requests_pkey PRIMARY KEY (id);

ALTER TABLE ONLY pull_requests
    ADD CONSTRAINT pull_requests_repo_id_number_key UNIQUE (repo_id, number);

ALTER TABLE ONLY push_mirror_event_receipts
    ADD CONSTRAINT push_mirror_event_receipts_pkey PRIMARY KEY (repo_id, event_id);

ALTER TABLE ONLY reactions
    ADD CONSTRAINT reactions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY reactions
    ADD CONSTRAINT reactions_target_kind_target_id_user_id_emoji_key UNIQUE (target_kind, target_id, user_id, emoji);

ALTER TABLE ONLY registry_scrub_checkpoint
    ADD CONSTRAINT registry_scrub_checkpoint_pkey PRIMARY KEY (id);

ALTER TABLE ONLY registry_tokens
    ADD CONSTRAINT registry_tokens_pkey PRIMARY KEY (id);

ALTER TABLE ONLY registry_tokens
    ADD CONSTRAINT registry_tokens_token_hash_key UNIQUE (token_hash);

ALTER TABLE ONLY release_asset_deletions
    ADD CONSTRAINT release_asset_deletions_pkey PRIMARY KEY (id);

ALTER TABLE ONLY release_assets
    ADD CONSTRAINT release_assets_pkey PRIMARY KEY (id);

ALTER TABLE ONLY releases
    ADD CONSTRAINT releases_pkey PRIMARY KEY (id);

ALTER TABLE ONLY releases
    ADD CONSTRAINT releases_repo_id_tag_key UNIQUE (repo_id, tag);

ALTER TABLE ONLY repo_collaborators
    ADD CONSTRAINT repo_collaborators_pkey PRIMARY KEY (repo_id, user_id);

ALTER TABLE ONLY repo_contributors
    ADD CONSTRAINT repo_contributors_pkey PRIMARY KEY (repo_id, email);

ALTER TABLE ONLY repo_counters
    ADD CONSTRAINT repo_counters_pkey PRIMARY KEY (repo_id);

ALTER TABLE ONLY repo_health
    ADD CONSTRAINT repo_health_pkey PRIMARY KEY (repo_id);

ALTER TABLE ONLY repo_push_mirrors
    ADD CONSTRAINT repo_push_mirrors_pkey PRIMARY KEY (id);

ALTER TABLE ONLY repo_push_mirrors
    ADD CONSTRAINT repo_push_mirrors_repo_id_url_key UNIQUE (repo_id, url);

ALTER TABLE ONLY repo_secret_protection
    ADD CONSTRAINT repo_secret_protection_pkey PRIMARY KEY (repo_id);

ALTER TABLE ONLY repo_topics
    ADD CONSTRAINT repo_topics_pkey PRIMARY KEY (repo_id, topic);

ALTER TABLE ONLY repos
    ADD CONSTRAINT repos_pkey PRIMARY KEY (id);

ALTER TABLE ONLY repository_import_batches
    ADD CONSTRAINT repository_import_batches_pkey PRIMARY KEY (id);

ALTER TABLE ONLY runners
    ADD CONSTRAINT runners_pkey PRIMARY KEY (id);

ALTER TABLE ONLY saml_login_state
    ADD CONSTRAINT saml_login_state_pkey PRIMARY KEY (provider, kind, state_id);

ALTER TABLE ONLY sast_reports
    ADD CONSTRAINT sast_reports_pkey PRIMARY KEY (job_id);

ALTER TABLE ONLY saved_replies
    ADD CONSTRAINT saved_replies_pkey PRIMARY KEY (id);

ALTER TABLE ONLY saved_replies
    ADD CONSTRAINT saved_replies_user_id_title_key UNIQUE (user_id, title);

ALTER TABLE ONLY scheduled_runs
    ADD CONSTRAINT scheduled_runs_pkey PRIMARY KEY (repo_id, schedule);

ALTER TABLE ONLY secret_history_findings
    ADD CONSTRAINT secret_history_findings_pkey PRIMARY KEY (repo_id, generation, object_id);

ALTER TABLE ONLY secret_history_scans
    ADD CONSTRAINT secret_history_scans_pkey PRIMARY KEY (repo_id);

ALTER TABLE ONLY sessions
    ADD CONSTRAINT sessions_pkey PRIMARY KEY (token);

ALTER TABLE ONLY site_settings
    ADD CONSTRAINT site_settings_pkey PRIMARY KEY (id);

ALTER TABLE ONLY ssh_keys
    ADD CONSTRAINT ssh_keys_fingerprint_key UNIQUE (fingerprint);

ALTER TABLE ONLY ssh_keys
    ADD CONSTRAINT ssh_keys_pkey PRIMARY KEY (id);

ALTER TABLE ONLY sso_providers
    ADD CONSTRAINT sso_providers_kind_name_key UNIQUE (kind, name);

ALTER TABLE ONLY sso_providers
    ADD CONSTRAINT sso_providers_pkey PRIMARY KEY (id);

ALTER TABLE ONLY sso_subject_owners
    ADD CONSTRAINT sso_subject_owners_pkey PRIMARY KEY (kind, issuer, subject);

ALTER TABLE ONLY stars
    ADD CONSTRAINT stars_pkey PRIMARY KEY (user_id, repo_id);

ALTER TABLE ONLY storage_jobs
    ADD CONSTRAINT storage_jobs_pkey PRIMARY KEY (id);

ALTER TABLE ONLY storage_upload_reservations
    ADD CONSTRAINT storage_upload_reservations_pkey PRIMARY KEY (id);

ALTER TABLE ONLY tag_protections
    ADD CONSTRAINT tag_protections_pkey PRIMARY KEY (id);

ALTER TABLE ONLY tag_protections
    ADD CONSTRAINT tag_protections_repo_id_pattern_key UNIQUE (repo_id, pattern);

ALTER TABLE ONLY tokens
    ADD CONSTRAINT tokens_pkey PRIMARY KEY (id);

ALTER TABLE ONLY tokens
    ADD CONSTRAINT tokens_token_hash_key UNIQUE (token_hash);

ALTER TABLE ONLY totp_recovery_codes
    ADD CONSTRAINT totp_recovery_codes_pkey PRIMARY KEY (id);

ALTER TABLE ONLY user_passkeys
    ADD CONSTRAINT user_passkeys_pkey PRIMARY KEY (id);

ALTER TABLE ONLY user_passkeys
    ADD CONSTRAINT user_passkeys_rp_id_credential_id_key UNIQUE (rp_id, credential_id);

ALTER TABLE ONLY users
    ADD CONSTRAINT users_email_key UNIQUE (email);

ALTER TABLE ONLY users
    ADD CONSTRAINT users_pkey PRIMARY KEY (id);

ALTER TABLE ONLY users
    ADD CONSTRAINT users_username_key UNIQUE (username);

ALTER TABLE ONLY watches
    ADD CONSTRAINT watches_pkey PRIMARY KEY (user_id, repo_id);

ALTER TABLE ONLY webhook_deliveries
    ADD CONSTRAINT webhook_deliveries_pkey PRIMARY KEY (id);

ALTER TABLE ONLY webhooks
    ADD CONSTRAINT webhooks_pkey PRIMARY KEY (id);

CREATE TABLE epics (
    id BIGSERIAL PRIMARY KEY,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    title TEXT NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE (repo_id, title)
);

CREATE TABLE epic_issues (
    epic_id BIGINT NOT NULL REFERENCES epics(id) ON DELETE CASCADE,
    issue_id BIGINT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    PRIMARY KEY (epic_id, issue_id)
);

CREATE TABLE issue_time_entries (
    id BIGSERIAL PRIMARY KEY,
    issue_id BIGINT NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    user_id BIGINT NOT NULL REFERENCES users(id),
    minutes BIGINT NOT NULL CHECK (minutes BETWEEN 1 AND 1440),
    worked_on TEXT NOT NULL,
    note TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE repository_pages (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    branch TEXT NOT NULL,
    directory TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    public_access BIGINT NOT NULL CHECK (public_access IN (0, 1)),
    published_at TEXT NOT NULL
);

-- Search and namespace maintenance functions

CREATE FUNCTION rebuild_account_namespace_claims() RETURNS void
    LANGUAGE sql
    AS $$
    DELETE FROM account_namespace_claims;
    INSERT INTO account_namespace_claims(name, holders)
    SELECT name, COUNT(*) FROM (
        SELECT username AS name FROM users
        UNION ALL
        SELECT name FROM orgs
    ) accounts GROUP BY name;
$$;

CREATE FUNCTION rebuild_entity_search() RETURNS void
    LANGUAGE sql
    AS $$
    DELETE FROM entity_index;
    INSERT INTO entity_index(kind, id, name, description)
    SELECT kind, id, name, description FROM searchable_entities;
$$;

-- Indexes

CREATE UNIQUE INDEX idx_issues_github ON issues (repo_id, github_key) WHERE github_key IS NOT NULL;

CREATE UNIQUE INDEX idx_pull_requests_github ON pull_requests (repo_id, github_key) WHERE github_key IS NOT NULL;

CREATE UNIQUE INDEX idx_issue_comments_github ON issue_comments (issue_id, github_key) WHERE github_key IS NOT NULL;

CREATE UNIQUE INDEX idx_pr_comments_github ON pr_comments (pr_id, github_key) WHERE github_key IS NOT NULL;

CREATE UNIQUE INDEX idx_releases_github ON releases (repo_id, github_key) WHERE github_key IS NOT NULL;

CREATE INDEX idx_notifications_delivery ON notifications(mail_due_ms, id) WHERE mail_due_ms IS NOT NULL;

CREATE INDEX idx_notifications_digest ON notifications(user_id, mail_digest_ms, id) WHERE mail_digest_ms IS NOT NULL;

CREATE INDEX idx_epic_issues_issue ON epic_issues(issue_id);

CREATE INDEX idx_issue_time_entries_issue ON issue_time_entries(issue_id, worked_on, id);

CREATE INDEX alert_deliveries_alert_idx ON alert_deliveries USING btree (alert_id, id);

CREATE INDEX alert_deliveries_due_idx ON alert_deliveries USING btree (available_at_ms, id);

CREATE INDEX audit_sink_deliveries_available_idx ON audit_sink_deliveries USING btree (available_at_ms, id);

CREATE INDEX audit_sink_deliveries_event_idx ON audit_sink_deliveries USING btree (event_id);

CREATE INDEX idx_activity_actor ON activity_log USING btree (actor_id, created_at DESC);

CREATE UNIQUE INDEX idx_activity_push_event ON activity_log USING btree (push_event_key);

CREATE INDEX idx_activity_repo ON activity_log USING btree (repo_id, created_at DESC);

CREATE INDEX idx_alerts_enabled ON alerts USING btree (enabled);

CREATE INDEX idx_artifact_pending_cleanup ON ci_artifact_pending_objects USING btree (cleanup_after, upload_id);

CREATE INDEX idx_artifacts_pipeline ON ci_artifacts USING btree (pipeline_id);

CREATE INDEX idx_assets_release ON release_assets USING btree (release_id);

CREATE INDEX idx_audit_action ON audit_events USING btree (action, ts DESC);

CREATE INDEX idx_audit_actor ON audit_events USING btree (actor_id, ts DESC);

CREATE INDEX idx_audit_target ON audit_events USING btree (target_type, target_id, ts DESC);

CREATE INDEX idx_audit_ts ON audit_events USING btree (ts DESC);

CREATE INDEX idx_auth_challenge_expiry ON auth_challenges USING btree (expires_at_ms);

CREATE INDEX idx_auth_challenge_user ON auth_challenges USING btree (user_id);

CREATE INDEX idx_ci_artifact_deletions_due ON ci_artifact_deletions USING btree (next_attempt_at, id);

CREATE INDEX idx_ci_cache_blob_path ON ci_cache USING btree (blob_path);

CREATE INDEX idx_ci_cache_blob_retry ON ci_cache_blob_deletions USING btree (retry_at, blob_path);

CREATE INDEX idx_ci_cache_lru ON ci_cache USING btree (last_used_at);

CREATE INDEX idx_ci_cache_ref_scope ON ci_cache USING btree (repo_id, ref_scope, version_hash, cache_key);

CREATE INDEX idx_ci_cache_repo_key ON ci_cache USING btree (repo_id, cache_key);

CREATE INDEX idx_ci_workspace_dispatch_order ON ci_workspace_dispatch USING btree (last_pipeline_dispatch, workspace_id);

CREATE INDEX idx_code_embeddings_model ON code_embeddings USING btree (repo_id, model, dim);

CREATE INDEX idx_code_embeddings_repo ON code_embeddings USING btree (repo_id);

CREATE INDEX idx_collab_user ON repo_collaborators USING btree (user_id);

CREATE INDEX idx_dependency_reports_created ON dependency_reports USING btree (created_at);

CREATE INDEX idx_dependency_rescans_due ON dependency_rescans USING btree (due_at, job_id);

CREATE INDEX idx_deployments_env ON deployments USING btree (environment_id, created_at DESC);

CREATE INDEX idx_deployments_repo ON deployments USING btree (repo_id, created_at DESC);

CREATE INDEX idx_deployments_state ON deployments USING btree (state) WHERE (state = ANY (ARRAY['pending'::text, 'in_progress'::text]));

CREATE INDEX idx_entity_index_fts ON entity_index USING gin (fts);

CREATE UNIQUE INDEX idx_entity_index_kind_id ON entity_index USING btree (kind, id);

CREATE INDEX idx_environments_repo ON environments USING btree (repo_id);

CREATE INDEX idx_file_index_fts ON file_index USING gin (fts);

CREATE INDEX idx_file_index_repo_ref ON file_index USING btree (repo_id, ref, path);

CREATE INDEX idx_gpg_key_issuer_handle ON gpg_key_issuers USING btree (handle, gpg_key_id);

CREATE INDEX idx_gpg_user ON gpg_keys USING btree (user_id);

CREATE INDEX idx_identities_user ON identities USING btree (user_id);

CREATE INDEX idx_import_batches_lease ON repository_import_batches USING btree (lease_until);

CREATE UNIQUE INDEX idx_imports_active_destination ON imports USING btree (destination_scope, destination_name) WHERE ((destination_scope <> ''::text) AND (status = ANY (ARRAY['pending'::text, 'running'::text])));

CREATE INDEX idx_imports_batch ON imports USING btree (batch_id);

CREATE INDEX idx_imports_user ON imports USING btree (user_id, created_at DESC);

CREATE INDEX idx_issue_board_cards_col ON issue_board_cards USING btree (column_id, "position");

CREATE INDEX idx_issue_board_columns_board ON issue_board_columns USING btree (board_id, "position");

CREATE INDEX idx_issue_boards_repo ON issue_boards USING btree (repo_id);

CREATE INDEX idx_issue_comments_issue ON issue_comments USING btree (issue_id);

CREATE INDEX idx_issues_repo_state ON issues USING btree (repo_id, state);

CREATE INDEX idx_jobs_pipeline ON jobs USING btree (pipeline_id);

CREATE INDEX idx_jobs_runner ON jobs USING btree (runner_id);

CREATE INDEX idx_jobs_runner_lease ON jobs USING btree (runner_lease_until) WHERE ((status = 'running'::text) AND ((runner_id IS NOT NULL) OR (runner_token_hash <> ''::text)));

CREATE INDEX idx_jobs_runner_token ON jobs USING btree (runner_token_hash) WHERE (runner_token_hash <> ''::text);

CREATE INDEX idx_jobs_status_labels ON jobs USING btree (status, labels);

CREATE INDEX idx_labels_repo ON labels USING btree (repo_id);

CREATE INDEX idx_lfs_objects_lru ON lfs_objects USING btree (last_used_at);

CREATE INDEX idx_lfs_objects_repo ON lfs_objects USING btree (repo_id);

CREATE INDEX idx_login_history_user ON login_history USING btree (user_id, ts DESC);

CREATE UNIQUE INDEX idx_runners_token ON runners(token_hash);

CREATE INDEX idx_merge_queue_active_branch ON merge_queue_entries USING btree (repo_id, target_branch, id) WHERE (status = ANY (ARRAY['queued'::text, 'checking'::text]));

CREATE UNIQUE INDEX idx_merge_queue_active_pr ON merge_queue_entries USING btree (pr_id) WHERE (status = ANY (ARRAY['queued'::text, 'checking'::text]));

CREATE INDEX idx_merge_queue_check ON merge_queue_entries USING btree (checked_at, id) WHERE ((status = ANY (ARRAY['queued'::text, 'checking'::text])) OR (cleanup_pending = 1));

CREATE INDEX idx_merge_queue_history ON merge_queue_entries USING btree (repo_id, target_branch, id DESC);

CREATE INDEX idx_merge_queue_pr ON merge_queue_entries USING btree (pr_id, id DESC);

CREATE INDEX idx_milestones_repo ON milestones USING btree (repo_id);

CREATE INDEX idx_mirror_target_ts ON backup_mirror_runs USING btree (target, started_at DESC);

CREATE INDEX idx_notif_user_unread ON notifications USING btree (user_id, read_at);

CREATE INDEX idx_open_pr_source_ci ON pull_requests USING btree (repo_id, source_branch) WHERE ((state = 'open'::text) AND (source_repo_id IS NULL));

CREATE UNIQUE INDEX idx_org_ci_active_job ON organization_ci_attempts USING btree (job_id) WHERE (finished_ms IS NULL);

CREATE INDEX idx_org_ci_active_pipeline ON organization_ci_attempts USING btree (pipeline_id) WHERE ((finished_ms IS NULL) AND (executor = 'local'::text));

CREATE INDEX idx_org_ci_finished ON organization_ci_attempts USING btree (finished_ms) WHERE (finished_ms IS NOT NULL);

CREATE INDEX idx_org_ci_usage_period ON organization_ci_attempts USING btree (org_id, started_ms, finished_ms);

CREATE INDEX idx_org_members_user ON org_members USING btree (user_id);

CREATE INDEX idx_org_storage_samples_day ON organization_storage_samples USING btree (day_ms);

CREATE INDEX idx_orgs_parent ON orgs USING btree (parent_id);

CREATE UNIQUE INDEX idx_orgs_path ON orgs USING btree (path);

CREATE INDEX idx_package_uploaded_blobs_digest ON package_uploaded_blobs USING btree (digest);

CREATE INDEX idx_package_uploaded_blobs_expiry ON package_uploaded_blobs USING btree (uploaded_at);

CREATE INDEX idx_package_version_blob_digest ON package_versions USING btree (digest);

CREATE INDEX idx_package_version_blobs_digest ON package_version_blobs USING btree (digest, kind, version_id);

CREATE INDEX idx_package_version_digest ON package_versions USING btree (package_id, digest);

CREATE INDEX idx_package_versions_pkg ON package_versions USING btree (package_id, uploaded_at DESC);

CREATE INDEX idx_packages_deleted ON packages USING btree (deleted_at);

CREATE INDEX idx_packages_lookup ON packages USING btree (registry, owner_login, name);

CREATE INDEX idx_packages_org ON packages USING btree (org_id);

CREATE INDEX idx_packages_owner ON packages USING btree (owner_id, registry);

CREATE INDEX idx_pipeline_active_leases_by_repo ON pipelines USING btree (repo_id, dispatch_until) WHERE ((dispatch_until > 0) AND (status = ANY (ARRAY['pending'::text, 'running'::text, 'awaiting_approval'::text])));

CREATE INDEX idx_pipeline_diagnoses_pipeline ON pipeline_diagnoses USING btree (pipeline_id, created_at);

CREATE INDEX idx_pipeline_dispatch_by_repo ON pipelines USING btree (repo_id, dispatch_ready, id) WHERE (status = ANY (ARRAY['pending'::text, 'running'::text, 'awaiting_approval'::text]));

CREATE UNIQUE INDEX idx_pipeline_push_event ON pipelines USING btree (push_event_key);

CREATE INDEX idx_pipelines_auto_merge_workflow_runs ON pipelines USING btree (repo_id, commit_sha, ref, trigger, workflow, created_at DESC, id DESC) WHERE (trigger = ANY (ARRAY['push'::text, 'pull_request'::text]));

CREATE INDEX idx_pipelines_dispatch_ready ON pipelines USING btree (dispatch_ready, id) WHERE (status = ANY (ARRAY['pending'::text, 'running'::text, 'awaiting_approval'::text]));

CREATE INDEX idx_pipelines_dispatch_until ON pipelines USING btree (dispatch_until) WHERE ((dispatch_until > 0) AND (status = ANY (ARRAY['pending'::text, 'running'::text, 'awaiting_approval'::text])));

CREATE INDEX idx_pipelines_repo ON pipelines USING btree (repo_id, created_at DESC);

CREATE INDEX idx_pipelines_commit_history ON pipelines(commit_sha, repo_id, id DESC);

CREATE INDEX idx_pr_comments_pr ON pr_comments USING btree (pr_id);

CREATE INDEX idx_pr_repo_state ON pull_requests USING btree (repo_id, state);

CREATE INDEX idx_pr_review_comments_resolved ON pr_review_comments USING btree (pr_id, resolved_at);

CREATE INDEX idx_pr_review_comments_review ON pr_review_comments USING btree (review_id);

CREATE INDEX idx_pr_review_dismissals_pr ON pr_review_dismissals USING btree (pr_id);

CREATE INDEX idx_pr_review_file ON pr_review_comments USING btree (pr_id, file, line);

CREATE INDEX idx_pr_review_pr ON pr_review_comments USING btree (pr_id);

CREATE INDEX idx_pr_reviews_author ON pr_reviews USING btree (author_id);

CREATE INDEX idx_pr_reviews_pr ON pr_reviews USING btree (pr_id, submitted_at);

CREATE INDEX idx_protect_repo ON branch_protections USING btree (repo_id);

CREATE INDEX idx_pull_requests_automerge ON pull_requests USING btree (auto_merge_enabled, state) WHERE ((auto_merge_enabled = 1) AND (state = 'open'::text));

CREATE INDEX idx_pwreset_user ON password_resets USING btree (user_id);

CREATE INDEX idx_reactions_target ON reactions USING btree (target_kind, target_id);

CREATE INDEX idx_recov_user ON totp_recovery_codes USING btree (user_id);

CREATE INDEX idx_registry_tokens_user ON registry_tokens USING btree (user_id);

CREATE INDEX idx_releases_repo ON releases USING btree (repo_id);

CREATE INDEX idx_repo_contributors_user ON repo_contributors USING btree (user_id);

CREATE INDEX idx_repo_push_mirror_due ON repo_push_mirrors USING btree (enabled, due_at_ms, id);

CREATE INDEX idx_repo_topics_topic ON repo_topics USING btree (topic);

CREATE INDEX idx_repos_deleted ON repos USING btree (deleted_at);

CREATE UNIQUE INDEX idx_repos_org_namespace_name ON repos USING btree (org_id, lower((name COLLATE "C"))) WHERE (org_id IS NOT NULL);

CREATE INDEX idx_repos_owner ON repos USING btree (owner_id);

CREATE UNIQUE INDEX idx_repos_personal_namespace_name ON repos USING btree (owner_id, lower((name COLLATE "C"))) WHERE (org_id IS NULL);

CREATE INDEX idx_runners_org ON runners USING btree (org_id);

CREATE INDEX idx_runners_repo ON runners USING btree (repo_id);

CREATE INDEX idx_runners_seen ON runners USING btree (last_seen);

CREATE INDEX idx_sast_reports_created ON sast_reports USING btree (created_at);

CREATE INDEX idx_saved_user ON saved_replies USING btree (user_id);

CREATE INDEX idx_secret_history_work ON secret_history_scans USING btree (updated_at, repo_id) WHERE ((status = ANY (ARRAY['queued'::text, 'running'::text])) OR (cleanup_pending = 1));

CREATE INDEX idx_sessions_user ON sessions USING btree (user_id);

CREATE INDEX idx_ssh_keys_user ON ssh_keys USING btree (user_id);

CREATE INDEX idx_sso_providers_kind ON sso_providers USING btree (kind);

CREATE INDEX idx_sso_subject_owners_user ON sso_subject_owners USING btree (user_id);

CREATE INDEX idx_stars_repo ON stars USING btree (repo_id);

CREATE INDEX idx_storage_jobs_kind ON storage_jobs USING btree (kind, started_at DESC);

CREATE INDEX idx_storage_upload_reservations_expiry ON storage_upload_reservations USING btree (expires_at);

CREATE INDEX idx_storage_upload_reservations_org ON storage_upload_reservations USING btree (org_id, expires_at);

CREATE INDEX idx_storage_upload_reservations_repo ON storage_upload_reservations USING btree (repo_id, expires_at);

CREATE INDEX idx_tokens_user ON tokens USING btree (user_id);

CREATE INDEX idx_user_passkeys ON user_passkeys USING btree (user_id, id);

CREATE INDEX idx_users_deleted ON users USING btree (deleted_at);

CREATE INDEX idx_wd_pending ON webhook_deliveries USING btree (status, next_run_at);

CREATE INDEX idx_wd_webhook ON webhook_deliveries USING btree (webhook_id, created_at DESC);

CREATE UNIQUE INDEX idx_webhook_push_event ON webhook_deliveries USING btree (webhook_id, push_event_key);

CREATE INDEX idx_webhooks_repo ON webhooks USING btree (repo_id);

CREATE INDEX idx_workspace_runner_leases ON jobs USING btree (pipeline_id) WHERE ((status = 'running'::text) AND (runner_id IS NOT NULL));

CREATE INDEX npm_dist_tags_version ON npm_dist_tags USING btree (package_id, version);

CREATE INDEX saml_login_state_expiration ON saml_login_state USING btree (expires_at);

-- Triggers

CREATE TRIGGER alert_clear_pending BEFORE UPDATE OF metric, op, threshold, webhook_url, transformer, enabled ON alerts FOR EACH ROW WHEN (((old.metric <> new.metric) OR (old.op <> new.op) OR (old.threshold <> new.threshold) OR (old.webhook_url <> new.webhook_url) OR (old.transformer <> new.transformer) OR (old.enabled <> new.enabled))) EXECUTE FUNCTION alert_clear_pending();

CREATE TRIGGER audit_sink_clear_pending BEFORE UPDATE OF kind, target, enabled, secret, filter ON audit_sinks FOR EACH ROW WHEN (((old.kind <> new.kind) OR (old.target <> new.target) OR (old.enabled <> new.enabled) OR (old.secret <> new.secret) OR (old.filter <> new.filter))) EXECUTE FUNCTION reset_audit_sink_deliveries();

CREATE TRIGGER audit_sink_enqueue AFTER INSERT ON audit_events FOR EACH ROW EXECUTE FUNCTION queue_audit_sink_delivery();

CREATE TRIGGER close_deleted_organization_job BEFORE DELETE ON jobs FOR EACH ROW EXECUTE FUNCTION close_deleted_organization_job();

CREATE TRIGGER enqueue_ci_cache_blob_deletion AFTER DELETE OR UPDATE OF blob_path ON ci_cache FOR EACH ROW EXECUTE FUNCTION enqueue_ci_cache_blob_deletion();

CREATE TRIGGER enqueue_release_asset_deletion AFTER DELETE ON release_assets FOR EACH ROW EXECUTE FUNCTION enqueue_release_asset_deletion();

CREATE TRIGGER record_organization_job_status AFTER UPDATE OF status ON jobs FOR EACH ROW WHEN ((old.status <> new.status)) EXECUTE FUNCTION record_organization_job_status();

CREATE TRIGGER record_organization_pipeline_lease AFTER UPDATE OF dispatch_token, dispatch_until ON pipelines FOR EACH ROW WHEN (((old.dispatch_token <> ''::text) AND ((new.dispatch_token <> old.dispatch_token) OR (new.dispatch_until > old.dispatch_until)))) EXECUTE FUNCTION record_organization_pipeline_lease();

CREATE TRIGGER renew_organization_runner_attempt AFTER UPDATE OF runner_lease_until ON jobs FOR EACH ROW WHEN (((old.status = 'running'::text) AND (new.status = 'running'::text) AND (new.runner_lease_until > old.runner_lease_until))) EXECUTE FUNCTION renew_organization_runner_attempt();

CREATE TRIGGER reserve_org_namespace AFTER INSERT OR DELETE OR UPDATE OF name ON orgs FOR EACH ROW EXECUTE FUNCTION reserve_account_namespace();

CREATE TRIGGER reserve_user_namespace AFTER INSERT OR DELETE OR UPDATE OF username ON users FOR EACH ROW EXECUTE FUNCTION reserve_account_namespace();

CREATE TRIGGER search_org_namespace AFTER UPDATE OF name ON orgs FOR EACH ROW WHEN (((new.name)::text IS DISTINCT FROM (old.name)::text)) EXECUTE FUNCTION sync_search_namespace();

CREATE TRIGGER search_repo_change AFTER INSERT OR DELETE OR UPDATE OF owner_id, org_id, name, description, deleted_at ON repos FOR EACH ROW EXECUTE FUNCTION sync_search_entity('repo');

CREATE TRIGGER search_user_change AFTER INSERT OR DELETE OR UPDATE OF username, deleted_at, retired_at ON users FOR EACH ROW EXECUTE FUNCTION sync_search_entity('user');

CREATE TRIGGER search_user_namespace AFTER UPDATE OF username ON users FOR EACH ROW WHEN (((new.username)::text IS DISTINCT FROM (old.username)::text)) EXECUTE FUNCTION sync_search_namespace();

-- Foreign keys

ALTER TABLE ONLY issues
    ADD CONSTRAINT issues_assignee_id_fkey FOREIGN KEY (assignee_id) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY activity_log
    ADD CONSTRAINT activity_log_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY activity_log
    ADD CONSTRAINT activity_log_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY alert_deliveries
    ADD CONSTRAINT alert_deliveries_alert_id_fkey FOREIGN KEY (alert_id) REFERENCES alerts(id) ON DELETE CASCADE;

ALTER TABLE ONLY audit_events
    ADD CONSTRAINT audit_events_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY audit_sink_deliveries
    ADD CONSTRAINT audit_sink_deliveries_event_id_fkey FOREIGN KEY (event_id) REFERENCES audit_events(id) ON DELETE CASCADE;

ALTER TABLE ONLY audit_sink_deliveries
    ADD CONSTRAINT audit_sink_deliveries_sink_id_fkey FOREIGN KEY (sink_id) REFERENCES audit_sinks(id) ON DELETE CASCADE;

ALTER TABLE ONLY auth_challenges
    ADD CONSTRAINT auth_challenges_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY branch_protections
    ADD CONSTRAINT branch_protections_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY ci_artifacts
    ADD CONSTRAINT ci_artifacts_job_id_fkey FOREIGN KEY (job_id) REFERENCES jobs(id) ON DELETE CASCADE;

ALTER TABLE ONLY ci_artifacts
    ADD CONSTRAINT ci_artifacts_pipeline_id_fkey FOREIGN KEY (pipeline_id) REFERENCES pipelines(id) ON DELETE CASCADE;

ALTER TABLE ONLY ci_cache
    ADD CONSTRAINT ci_cache_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY ci_schedule_checkpoints
    ADD CONSTRAINT ci_schedule_checkpoints_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY ci_secrets
    ADD CONSTRAINT ci_secrets_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY code_embeddings
    ADD CONSTRAINT code_embeddings_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY commit_signatures
    ADD CONSTRAINT commit_signatures_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY dependency_reports
    ADD CONSTRAINT dependency_reports_job_id_fkey FOREIGN KEY (job_id) REFERENCES jobs(id) ON DELETE CASCADE;

ALTER TABLE ONLY dependency_rescans
    ADD CONSTRAINT dependency_rescans_job_id_fkey FOREIGN KEY (job_id) REFERENCES dependency_reports(job_id) ON DELETE CASCADE;

ALTER TABLE ONLY deployment_deliveries
    ADD CONSTRAINT deployment_deliveries_deployment_id_fkey FOREIGN KEY (deployment_id) REFERENCES deployments(id) ON DELETE CASCADE;

ALTER TABLE ONLY deployments
    ADD CONSTRAINT deployments_approved_by_fkey FOREIGN KEY (approved_by) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY deployments
    ADD CONSTRAINT deployments_environment_id_fkey FOREIGN KEY (environment_id) REFERENCES environments(id) ON DELETE CASCADE;

ALTER TABLE ONLY deployments
    ADD CONSTRAINT deployments_pipeline_id_fkey FOREIGN KEY (pipeline_id) REFERENCES pipelines(id) ON DELETE SET NULL;

ALTER TABLE ONLY deployments
    ADD CONSTRAINT deployments_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY deployments
    ADD CONSTRAINT deployments_triggered_by_fkey FOREIGN KEY (triggered_by) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY email_verifications
    ADD CONSTRAINT email_verifications_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY environments
    ADD CONSTRAINT environments_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY gpg_key_issuers
    ADD CONSTRAINT gpg_key_issuers_gpg_key_id_fkey FOREIGN KEY (gpg_key_id) REFERENCES gpg_keys(id) ON DELETE CASCADE;

ALTER TABLE ONLY gpg_keys
    ADD CONSTRAINT gpg_keys_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY group_merge_approvals
    ADD CONSTRAINT group_merge_approvals_org_id_fkey FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE CASCADE;

ALTER TABLE ONLY identities
    ADD CONSTRAINT identities_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY imports
    ADD CONSTRAINT imports_batch_id_fkey FOREIGN KEY (batch_id) REFERENCES repository_import_batches(id) ON DELETE SET NULL;

ALTER TABLE ONLY imports
    ADD CONSTRAINT imports_target_repo_fkey FOREIGN KEY (target_repo) REFERENCES repos(id) ON DELETE SET NULL;

ALTER TABLE ONLY imports
    ADD CONSTRAINT imports_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY issue_board_cards
    ADD CONSTRAINT issue_board_cards_board_id_fkey FOREIGN KEY (board_id) REFERENCES issue_boards(id) ON DELETE CASCADE;

ALTER TABLE ONLY issue_board_cards
    ADD CONSTRAINT issue_board_cards_column_id_fkey FOREIGN KEY (column_id) REFERENCES issue_board_columns(id) ON DELETE CASCADE;

ALTER TABLE ONLY issue_board_cards
    ADD CONSTRAINT issue_board_cards_issue_id_fkey FOREIGN KEY (issue_id) REFERENCES issues(id) ON DELETE CASCADE;

ALTER TABLE ONLY issue_board_columns
    ADD CONSTRAINT issue_board_columns_board_id_fkey FOREIGN KEY (board_id) REFERENCES issue_boards(id) ON DELETE CASCADE;

ALTER TABLE ONLY issue_board_columns
    ADD CONSTRAINT issue_board_columns_label_id_fkey FOREIGN KEY (label_id) REFERENCES labels(id) ON DELETE SET NULL;

ALTER TABLE ONLY issue_boards
    ADD CONSTRAINT issue_boards_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY issue_comments
    ADD CONSTRAINT issue_comments_author_id_fkey FOREIGN KEY (author_id) REFERENCES users(id);

ALTER TABLE ONLY issue_comments
    ADD CONSTRAINT issue_comments_issue_id_fkey FOREIGN KEY (issue_id) REFERENCES issues(id) ON DELETE CASCADE;

ALTER TABLE ONLY issue_labels
    ADD CONSTRAINT issue_labels_issue_id_fkey FOREIGN KEY (issue_id) REFERENCES issues(id) ON DELETE CASCADE;

ALTER TABLE ONLY issue_labels
    ADD CONSTRAINT issue_labels_label_id_fkey FOREIGN KEY (label_id) REFERENCES labels(id) ON DELETE CASCADE;

ALTER TABLE ONLY issues
    ADD CONSTRAINT issues_author_id_fkey FOREIGN KEY (author_id) REFERENCES users(id);

ALTER TABLE ONLY issues
    ADD CONSTRAINT issues_milestone_id_fkey FOREIGN KEY (milestone_id) REFERENCES milestones(id) ON DELETE SET NULL;

ALTER TABLE ONLY issues
    ADD CONSTRAINT issues_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY job_logs
    ADD CONSTRAINT job_logs_job_id_fkey FOREIGN KEY (job_id) REFERENCES jobs(id) ON DELETE CASCADE;

ALTER TABLE ONLY jobs
    ADD CONSTRAINT jobs_pipeline_id_fkey FOREIGN KEY (pipeline_id) REFERENCES pipelines(id) ON DELETE CASCADE;

ALTER TABLE ONLY jobs
    ADD CONSTRAINT jobs_runner_deployment_id_fkey FOREIGN KEY (runner_deployment_id) REFERENCES deployments(id) ON DELETE SET NULL;

ALTER TABLE ONLY jobs
    ADD CONSTRAINT jobs_runner_id_fkey FOREIGN KEY (runner_id) REFERENCES runners(id) ON DELETE SET NULL;

ALTER TABLE ONLY labels
    ADD CONSTRAINT labels_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY lfs_objects
    ADD CONSTRAINT lfs_objects_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY login_history
    ADD CONSTRAINT login_history_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY merge_queue_entries
    ADD CONSTRAINT merge_queue_entries_pipeline_id_fkey FOREIGN KEY (pipeline_id) REFERENCES pipelines(id) ON DELETE SET NULL;

ALTER TABLE ONLY merge_queue_entries
    ADD CONSTRAINT merge_queue_entries_pr_id_fkey FOREIGN KEY (pr_id) REFERENCES pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY merge_queue_entries
    ADD CONSTRAINT merge_queue_entries_queued_by_fkey FOREIGN KEY (queued_by) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY merge_queue_entries
    ADD CONSTRAINT merge_queue_entries_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY merge_queue_settings
    ADD CONSTRAINT merge_queue_settings_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY milestones
    ADD CONSTRAINT milestones_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY notif_prefs
    ADD CONSTRAINT notif_prefs_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY notifications
    ADD CONSTRAINT notifications_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY notifications
    ADD CONSTRAINT notifications_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY npm_dist_tags
    ADD CONSTRAINT npm_dist_tags_package_id_version_fkey FOREIGN KEY (package_id, version) REFERENCES package_versions(package_id, version) ON DELETE CASCADE;

ALTER TABLE ONLY org_members
    ADD CONSTRAINT org_members_org_id_fkey FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE CASCADE;

ALTER TABLE ONLY org_members
    ADD CONSTRAINT org_members_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY orgs
    ADD CONSTRAINT orgs_creator_id_fkey FOREIGN KEY (creator_id) REFERENCES users(id) ON DELETE RESTRICT;

ALTER TABLE ONLY orgs
    ADD CONSTRAINT orgs_parent_id_fkey FOREIGN KEY (parent_id) REFERENCES orgs(id) ON DELETE CASCADE;

ALTER TABLE ONLY package_uploaded_blobs
    ADD CONSTRAINT package_uploaded_blobs_digest_fkey FOREIGN KEY (digest) REFERENCES package_blobs(digest) ON DELETE CASCADE;

ALTER TABLE ONLY package_uploaded_blobs
    ADD CONSTRAINT package_uploaded_blobs_package_id_fkey FOREIGN KEY (package_id) REFERENCES packages(id) ON DELETE CASCADE;

ALTER TABLE ONLY package_uploads
    ADD CONSTRAINT package_uploads_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY package_uploads
    ADD CONSTRAINT package_uploads_package_id_fkey FOREIGN KEY (package_id) REFERENCES packages(id) ON DELETE CASCADE;

ALTER TABLE ONLY package_version_blobs
    ADD CONSTRAINT package_version_blobs_digest_fkey FOREIGN KEY (digest) REFERENCES package_blobs(digest) ON DELETE CASCADE;

ALTER TABLE ONLY package_version_blobs
    ADD CONSTRAINT package_version_blobs_version_id_fkey FOREIGN KEY (version_id) REFERENCES package_versions(id) ON DELETE CASCADE;

ALTER TABLE ONLY package_versions
    ADD CONSTRAINT package_versions_package_id_fkey FOREIGN KEY (package_id) REFERENCES packages(id) ON DELETE CASCADE;

ALTER TABLE ONLY package_versions
    ADD CONSTRAINT package_versions_uploaded_by_fkey FOREIGN KEY (uploaded_by) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY packages
    ADD CONSTRAINT packages_org_id_fkey FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE CASCADE;

ALTER TABLE ONLY packages
    ADD CONSTRAINT packages_owner_id_fkey FOREIGN KEY (owner_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY passkey_user_handles
    ADD CONSTRAINT passkey_user_handles_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY password_resets
    ADD CONSTRAINT password_resets_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY pipeline_diagnoses
    ADD CONSTRAINT pipeline_diagnoses_job_id_fkey FOREIGN KEY (job_id) REFERENCES jobs(id) ON DELETE CASCADE;

ALTER TABLE ONLY pipeline_diagnoses
    ADD CONSTRAINT pipeline_diagnoses_pipeline_id_fkey FOREIGN KEY (pipeline_id) REFERENCES pipelines(id) ON DELETE CASCADE;

ALTER TABLE ONLY pipelines
    ADD CONSTRAINT pipelines_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_comments
    ADD CONSTRAINT pr_comments_author_id_fkey FOREIGN KEY (author_id) REFERENCES users(id);

ALTER TABLE ONLY pr_comments
    ADD CONSTRAINT pr_comments_pr_id_fkey FOREIGN KEY (pr_id) REFERENCES pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_labels
    ADD CONSTRAINT pr_labels_label_id_fkey FOREIGN KEY (label_id) REFERENCES labels(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_labels
    ADD CONSTRAINT pr_labels_pr_id_fkey FOREIGN KEY (pr_id) REFERENCES pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_review_comments
    ADD CONSTRAINT pr_review_comments_author_id_fkey FOREIGN KEY (author_id) REFERENCES users(id);

ALTER TABLE ONLY pr_review_comments
    ADD CONSTRAINT pr_review_comments_pr_id_fkey FOREIGN KEY (pr_id) REFERENCES pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_review_comments
    ADD CONSTRAINT pr_review_comments_resolved_by_fkey FOREIGN KEY (resolved_by) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY pr_review_comments
    ADD CONSTRAINT pr_review_comments_review_id_fkey FOREIGN KEY (review_id) REFERENCES pr_reviews(id) ON DELETE SET NULL;

ALTER TABLE ONLY pr_review_dismissals
    ADD CONSTRAINT pr_review_dismissals_dismissed_by_fkey FOREIGN KEY (dismissed_by) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY pr_review_dismissals
    ADD CONSTRAINT pr_review_dismissals_pr_id_fkey FOREIGN KEY (pr_id) REFERENCES pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_review_dismissals
    ADD CONSTRAINT pr_review_dismissals_reviewer_id_fkey FOREIGN KEY (reviewer_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_reviewers
    ADD CONSTRAINT pr_reviewers_pr_id_fkey FOREIGN KEY (pr_id) REFERENCES pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_reviewers
    ADD CONSTRAINT pr_reviewers_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_reviews
    ADD CONSTRAINT pr_reviews_author_id_fkey FOREIGN KEY (author_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY pr_reviews
    ADD CONSTRAINT pr_reviews_pr_id_fkey FOREIGN KEY (pr_id) REFERENCES pull_requests(id) ON DELETE CASCADE;

ALTER TABLE ONLY pull_requests
    ADD CONSTRAINT pull_requests_author_id_fkey FOREIGN KEY (author_id) REFERENCES users(id);

ALTER TABLE ONLY pull_requests
    ADD CONSTRAINT pull_requests_auto_merge_by_fkey FOREIGN KEY (auto_merge_by) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY pull_requests
    ADD CONSTRAINT pull_requests_milestone_id_fkey FOREIGN KEY (milestone_id) REFERENCES milestones(id) ON DELETE SET NULL;

ALTER TABLE ONLY pull_requests
    ADD CONSTRAINT pull_requests_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY pull_requests
    ADD CONSTRAINT pull_requests_source_repo_id_fkey FOREIGN KEY (source_repo_id) REFERENCES repos(id) ON DELETE SET NULL;

ALTER TABLE ONLY push_mirror_event_receipts
    ADD CONSTRAINT push_mirror_event_receipts_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY reactions
    ADD CONSTRAINT reactions_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY registry_tokens
    ADD CONSTRAINT registry_tokens_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY release_assets
    ADD CONSTRAINT release_assets_release_id_fkey FOREIGN KEY (release_id) REFERENCES releases(id) ON DELETE CASCADE;

ALTER TABLE ONLY releases
    ADD CONSTRAINT releases_author_id_fkey FOREIGN KEY (author_id) REFERENCES users(id);

ALTER TABLE ONLY releases
    ADD CONSTRAINT releases_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY repo_collaborators
    ADD CONSTRAINT repo_collaborators_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY repo_collaborators
    ADD CONSTRAINT repo_collaborators_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY repo_contributors
    ADD CONSTRAINT repo_contributors_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY repo_contributors
    ADD CONSTRAINT repo_contributors_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY repo_counters
    ADD CONSTRAINT repo_counters_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY repo_health
    ADD CONSTRAINT repo_health_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY repo_push_mirrors
    ADD CONSTRAINT repo_push_mirrors_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY repo_secret_protection
    ADD CONSTRAINT repo_secret_protection_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY repo_topics
    ADD CONSTRAINT repo_topics_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY repos
    ADD CONSTRAINT repos_org_id_fkey FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE RESTRICT;

ALTER TABLE ONLY repos
    ADD CONSTRAINT repos_owner_id_fkey FOREIGN KEY (owner_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY repos
    ADD CONSTRAINT repos_parent_id_fkey FOREIGN KEY (parent_id) REFERENCES repos(id) ON DELETE SET NULL;

ALTER TABLE ONLY runners
    ADD CONSTRAINT runners_org_id_fkey FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE CASCADE;

ALTER TABLE ONLY runners
    ADD CONSTRAINT runners_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY sast_reports
    ADD CONSTRAINT sast_reports_job_id_fkey FOREIGN KEY (job_id) REFERENCES jobs(id) ON DELETE CASCADE;

ALTER TABLE ONLY saved_replies
    ADD CONSTRAINT saved_replies_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY scheduled_runs
    ADD CONSTRAINT scheduled_runs_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY secret_history_findings
    ADD CONSTRAINT secret_history_findings_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES secret_history_scans(repo_id) ON DELETE CASCADE;

ALTER TABLE ONLY secret_history_scans
    ADD CONSTRAINT secret_history_scans_actor_id_fkey FOREIGN KEY (actor_id) REFERENCES users(id) ON DELETE SET NULL;

ALTER TABLE ONLY secret_history_scans
    ADD CONSTRAINT secret_history_scans_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY sessions
    ADD CONSTRAINT sessions_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY ssh_keys
    ADD CONSTRAINT ssh_keys_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY sso_subject_owners
    ADD CONSTRAINT sso_subject_owners_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY stars
    ADD CONSTRAINT stars_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY stars
    ADD CONSTRAINT stars_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY storage_upload_reservations
    ADD CONSTRAINT storage_upload_reservations_org_id_fkey FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE CASCADE;

ALTER TABLE ONLY storage_upload_reservations
    ADD CONSTRAINT storage_upload_reservations_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY tag_protections
    ADD CONSTRAINT tag_protections_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY tokens
    ADD CONSTRAINT tokens_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY totp_recovery_codes
    ADD CONSTRAINT totp_recovery_codes_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY user_passkeys
    ADD CONSTRAINT user_passkeys_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY watches
    ADD CONSTRAINT watches_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY watches
    ADD CONSTRAINT watches_user_id_fkey FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE CASCADE;

ALTER TABLE ONLY webhook_deliveries
    ADD CONSTRAINT webhook_deliveries_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

ALTER TABLE ONLY webhook_deliveries
    ADD CONSTRAINT webhook_deliveries_webhook_id_fkey FOREIGN KEY (webhook_id) REFERENCES webhooks(id) ON DELETE CASCADE;

ALTER TABLE ONLY webhooks
    ADD CONSTRAINT webhooks_repo_id_fkey FOREIGN KEY (repo_id) REFERENCES repos(id) ON DELETE CASCADE;

-- Initial application state

INSERT INTO alert_evaluator (id, lease_token, lease_until_ms) VALUES (1, '', 0);

INSERT INTO organization_usage_state (id, tracked_since_ms)
VALUES (1, CAST(FLOOR(EXTRACT(EPOCH FROM clock_timestamp()) * 1000) AS BIGINT));

INSERT INTO registry_scrub_checkpoint (id, last_digest) VALUES (1, '');

INSERT INTO site_settings (id, maintenance, maintenance_msg, updated_at, allow_registration, default_repo_private, site_name, require_2fa_global, backup_encrypted) VALUES (1, 0, 'The site is undergoing maintenance.', '', 0, 1, '', 0, 0);
