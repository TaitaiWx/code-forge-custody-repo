-- SQLite schema for a new Forge installation.

-- Tables

CREATE TABLE activity_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id    INTEGER REFERENCES repos(id) ON DELETE CASCADE,
    actor_id   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    kind       TEXT NOT NULL,                -- 'push'|'pr.opened'|'pr.merged'|'issue.opened'|...
    payload    TEXT NOT NULL,                -- JSON
    created_at TEXT NOT NULL,
    push_event_key TEXT
);

CREATE TABLE alert_deliveries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    alert_id INTEGER NOT NULL REFERENCES alerts(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('ok', 'firing')),
    value REAL NOT NULL,
    fired_at TEXT NOT NULL,
    available_at_ms INTEGER NOT NULL,
    lease_until_ms INTEGER NOT NULL DEFAULT 0,
    lease_token TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE alert_evaluator (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    lease_token TEXT NOT NULL DEFAULT '',
    lease_until_ms INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE alerts (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    name            TEXT    NOT NULL UNIQUE,            -- "prod-queue-jam", "main-disk-full"
    metric          TEXT    NOT NULL,                   -- 'ci_queue_depth' | 'disk_pct' | 'webhook_pending' | 'failed_pushes_5m'
    op              TEXT    NOT NULL DEFAULT '>',       -- '>' or '<'
    threshold       REAL    NOT NULL,
    -- Webhook URL receives a POST with JSON: {alert, metric, value, threshold, state, fired_at}
    webhook_url     TEXT    NOT NULL,
    -- Optional Slack-style transformer ("slack", "raw"); raw posts the JSON above.
    transformer     TEXT    NOT NULL DEFAULT 'raw',
    -- Last evaluated state — 'ok' or 'firing'. Used to avoid double-firing.
    state           TEXT    NOT NULL DEFAULT 'ok',
    last_value      REAL    NOT NULL DEFAULT 0,
    last_fired_at   TEXT    NOT NULL DEFAULT '',
    last_recovered_at TEXT  NOT NULL DEFAULT '',
    enabled         INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT    NOT NULL,
    updated_at      TEXT    NOT NULL,
    evaluation_revision INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE audit_events (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    ts          TEXT    NOT NULL,
    actor_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    actor_name  TEXT    NOT NULL DEFAULT '',
    action      TEXT    NOT NULL,                  -- 'user.login', 'repo.delete', etc.
    target_type TEXT    NOT NULL DEFAULT '',       -- 'repo' | 'user' | 'secret' | ...
    target_id   INTEGER NOT NULL DEFAULT 0,
    target_name TEXT    NOT NULL DEFAULT '',       -- human-readable (e.g. "alice/api")
    ip          TEXT    NOT NULL DEFAULT '',
    user_agent  TEXT    NOT NULL DEFAULT '',
    detail      TEXT    NOT NULL DEFAULT ''        -- JSON blob, optional
);

CREATE TABLE audit_sink_deliveries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sink_id INTEGER NOT NULL REFERENCES audit_sinks(id) ON DELETE CASCADE,
    event_id INTEGER NOT NULL REFERENCES audit_events(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    available_at_ms INTEGER NOT NULL DEFAULT 0,
    lease_until_ms INTEGER NOT NULL DEFAULT 0,
    lease_token TEXT NOT NULL DEFAULT '',
    UNIQUE (sink_id, event_id)
);

CREATE TABLE audit_sinks (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind         TEXT    NOT NULL,     -- 'file' | 'syslog' | 'webhook'
    target       TEXT    NOT NULL,     -- file path / "udp://host:514" / "https://hook.example.com/..."
    enabled      INTEGER NOT NULL DEFAULT 1,
    secret       TEXT    NOT NULL DEFAULT '',  -- HMAC key (webhook) or token (syslog tag)
    filter       TEXT    NOT NULL DEFAULT '',  -- comma-separated action prefixes; '' = all
    created_at   TEXT    NOT NULL,
    last_ok_at   TEXT    NOT NULL DEFAULT '',
    last_err_at  TEXT    NOT NULL DEFAULT '',
    last_err_msg TEXT    NOT NULL DEFAULT '',
    delivery_generation INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE auth_challenges (
    token_hash TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    binding TEXT NOT NULL,
    user_id INTEGER REFERENCES users(id) ON DELETE CASCADE,
    payload TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    UNIQUE (kind, binding)
);

CREATE TABLE backup_mirror_runs (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    target       TEXT    NOT NULL,           -- 'rsync:user@host:/path' | 's3:bucket/prefix'
    backup_file  TEXT    NOT NULL,
    started_at   TEXT    NOT NULL,
    finished_at  TEXT    NOT NULL DEFAULT '',
    status       TEXT    NOT NULL DEFAULT 'running',
    bytes_sent   INTEGER NOT NULL DEFAULT 0,
    notes        TEXT    NOT NULL DEFAULT ''
);

CREATE TABLE branch_protections (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id         INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    pattern         TEXT    NOT NULL,             -- glob, e.g. "main", "release/*"
    require_pr      INTEGER NOT NULL DEFAULT 1,
    block_force_push INTEGER NOT NULL DEFAULT 1,
    block_deletion  INTEGER NOT NULL DEFAULT 1,
    created_at      TEXT    NOT NULL,
    required_approvals      INTEGER NOT NULL DEFAULT 0,
    dismiss_stale_on_push   INTEGER NOT NULL DEFAULT 0,
    require_codeowner_review INTEGER NOT NULL DEFAULT 0,
    require_threads_resolved INTEGER NOT NULL DEFAULT 0,
    UNIQUE (repo_id, pattern)
);

CREATE TABLE ci_artifact_deletions (
    id INTEGER PRIMARY KEY,
    pipeline_id INTEGER NOT NULL,
    job_id INTEGER NOT NULL,
    storage_path TEXT NOT NULL UNIQUE,
    next_attempt_at INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE ci_artifact_pending_objects (
    upload_id TEXT NOT NULL PRIMARY KEY,
    pipeline_id BIGINT NOT NULL,
    job_id BIGINT NOT NULL,
    storage_path TEXT NOT NULL UNIQUE,
    expires_at BIGINT NOT NULL,
    cleanup_after BIGINT NOT NULL,
    cleanup_lease_until BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE ci_artifacts (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    pipeline_id  INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    job_id       INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    size_bytes   INTEGER NOT NULL,
    storage_path TEXT    NOT NULL,
    created_at   TEXT    NOT NULL
);

CREATE TABLE ci_cache (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id       INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    -- User-supplied key: typically a hash-of-deps expression. Length cap is
    -- documented in the API handler, not enforced here.
    cache_key     TEXT    NOT NULL,
    -- Hash forged adds on top of cache_key so workflows on different OS / arch
    -- can't accidentally share a cache. Currently SHA-256 of "os|arch|key".
    version_hash  TEXT    NOT NULL,
    -- Path to the stored blob, relative to the artifacts dir. Format:
    -- ci-cache/<repo_id>/<sha256-of-version_hash>.tar.zst
    blob_path     TEXT    NOT NULL,
    blob_size     INTEGER NOT NULL,
    sha256        TEXT    NOT NULL,
    created_at    TEXT    NOT NULL,
    last_used_at  TEXT    NOT NULL,
    ref_scope TEXT NOT NULL DEFAULT '',
    UNIQUE (repo_id, cache_key, version_hash)
);

CREATE TABLE ci_cache_blob_deletions (
    blob_path TEXT PRIMARY KEY,
    repo_id BIGINT NOT NULL,
    retry_at BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE ci_schedule_checkpoints (
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    workflow TEXT NOT NULL,
    configuration_hash TEXT NOT NULL,
    checked_through INTEGER NOT NULL,
    PRIMARY KEY (repo_id, workflow)
);

CREATE TABLE ci_secrets (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    name       TEXT    NOT NULL,
    encrypted  TEXT    NOT NULL,
    created_at TEXT    NOT NULL,
    updated_at TEXT    NOT NULL,
    UNIQUE (repo_id, name)
);

CREATE TABLE ci_workspace_dispatch (
    workspace_id TEXT PRIMARY KEY,
    pipeline_limit INTEGER NOT NULL DEFAULT 4 CHECK (pipeline_limit BETWEEN 1 AND 1024),
    runner_job_limit INTEGER NOT NULL DEFAULT 16 CHECK (runner_job_limit BETWEEN 1 AND 4096),
    last_pipeline_dispatch BIGINT NOT NULL DEFAULT 0,
    last_runner_dispatch BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE code_embeddings (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    -- File path within the repo, relative to repo root.
    file_path   TEXT    NOT NULL,
    -- Commit SHA the embedding was computed against. Lets the indexer skip
    -- re-embedding files that haven't changed.
    sha256      TEXT    NOT NULL,
    -- Vector dimensionality (e.g. 1536 for OpenAI text-embedding-3-small).
    -- Stored per-row so we can mix models or upgrade without a migration.
    dim         INTEGER NOT NULL,
    -- Raw little-endian float32 bytes, length = dim * 4.
    vector      BLOB    NOT NULL,
    -- Snippet of file content used to compute the embedding. Capped at a
    -- few KB so the row is small. Returned with search results so the UI
    -- has a preview without a second roundtrip.
    snippet     TEXT    NOT NULL DEFAULT '',
    updated_at  TEXT    NOT NULL,
    model TEXT NOT NULL DEFAULT '',
    UNIQUE (repo_id, file_path)
);

CREATE TABLE commit_signatures (
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    commit_sha  TEXT    NOT NULL,
    verified    INTEGER NOT NULL DEFAULT 0,
    signer      TEXT    NOT NULL DEFAULT '',  -- email/keyid/etc that signed
    method      TEXT    NOT NULL DEFAULT '',  -- 'gpg' | 'ssh' | ''
    checked_at  TEXT    NOT NULL,
    PRIMARY KEY (repo_id, commit_sha)
);

CREATE TABLE dependency_reports (
    job_id INTEGER PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    content_digest TEXT NOT NULL,
    package_count INTEGER NOT NULL CHECK (package_count > 0),
    finding_count INTEGER NOT NULL CHECK (finding_count >= 0),
    findings TEXT NOT NULL,
    created_at TEXT NOT NULL,
    attempt_token_hash TEXT NOT NULL DEFAULT ''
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

CREATE TABLE deployment_deliveries (
    deployment_id   INTEGER PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE,
    sync_state      TEXT NOT NULL DEFAULT '' CHECK (sync_state IN ('', 'dispatching', 'submitted', 'unknown')),
    requested_at    TEXT NOT NULL DEFAULT '',
    observed_at     TEXT NOT NULL DEFAULT '',
    sync_status     TEXT NOT NULL DEFAULT '',
    health_status   TEXT NOT NULL DEFAULT '',
    revision        TEXT NOT NULL DEFAULT '',
    operation_phase TEXT NOT NULL DEFAULT ''
);

CREATE TABLE deployments (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id         INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    environment_id  INTEGER NOT NULL REFERENCES environments(id) ON DELETE CASCADE,
    environment_name TEXT   NOT NULL,                      -- denormalized for fast lookup
    commit_sha      TEXT    NOT NULL,
    branch          TEXT    NOT NULL DEFAULT '',
    state           TEXT    NOT NULL DEFAULT 'pending',    -- 'pending' | 'in_progress' | 'success' | 'failed' | 'rejected'
    pipeline_id     INTEGER REFERENCES pipelines(id) ON DELETE SET NULL,
    triggered_by    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    triggered_by_name TEXT  NOT NULL DEFAULT '',
    approved_by     INTEGER REFERENCES users(id) ON DELETE SET NULL,
    approved_by_name TEXT   NOT NULL DEFAULT '',
    log_url         TEXT    NOT NULL DEFAULT '',           -- optional link to external CD logs
    description     TEXT    NOT NULL DEFAULT '',
    created_at      TEXT    NOT NULL,
    updated_at      TEXT    NOT NULL,
    finished_at     TEXT    NOT NULL DEFAULT '',
    gitops_revision TEXT NOT NULL DEFAULT '',
    argo_application TEXT NOT NULL DEFAULT '',
    argo_namespace TEXT NOT NULL DEFAULT '',
    argo_project TEXT NOT NULL DEFAULT ''
);

CREATE TABLE email_verifications (
    token       TEXT PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    email       TEXT NOT NULL,           -- the email being verified (may differ from current)
    created_at  TEXT NOT NULL,
    expires_at  TEXT NOT NULL,
    used_at     TEXT
);

CREATE TABLE environments (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id         INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    name            TEXT    NOT NULL,
    url             TEXT    NOT NULL DEFAULT '',          -- where the env lives, e.g. https://staging.example.com
    description     TEXT    NOT NULL DEFAULT '',
    require_approval INTEGER NOT NULL DEFAULT 0,           -- 0 = auto-deploy on push, 1 = manual gate
    branch_pattern  TEXT    NOT NULL DEFAULT '',           -- glob; '' = any branch
    created_at      TEXT    NOT NULL,
    updated_at      TEXT    NOT NULL,
    UNIQUE (repo_id, name)
);

CREATE TABLE gpg_key_issuers (
    gpg_key_id INTEGER NOT NULL REFERENCES gpg_keys(id) ON DELETE CASCADE,
    handle TEXT NOT NULL,
    PRIMARY KEY (gpg_key_id, handle)
);

CREATE TABLE gpg_keys (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    key_id      TEXT    NOT NULL,             -- 16-char hex (long key id)
    fingerprint TEXT    NOT NULL UNIQUE,
    public_key  TEXT    NOT NULL,             -- ASCII-armored
    emails      TEXT    NOT NULL DEFAULT '',  -- comma-separated identity emails
    created_at  TEXT    NOT NULL
);

CREATE TABLE group_merge_approvals (
    org_id INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    branch TEXT NOT NULL,
    required_approvals INTEGER NOT NULL CHECK (required_approvals BETWEEN 1 AND 100),
    PRIMARY KEY (org_id, branch)
);

CREATE TABLE identities (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider    TEXT    NOT NULL,        -- 'oidc:keycloak' | 'ldap' | 'saml:...'
    sub         TEXT    NOT NULL,        -- provider's stable user id (oidc 'sub' / LDAP DN)
    email       TEXT    NOT NULL DEFAULT '',
    created_at  TEXT    NOT NULL,
    issuer TEXT NOT NULL DEFAULT '',
    revoked_at TEXT NOT NULL DEFAULT '',
    UNIQUE (provider, sub)
);

CREATE TABLE imports (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    source_url  TEXT    NOT NULL,
    target_repo INTEGER REFERENCES repos(id) ON DELETE SET NULL,
    status      TEXT    NOT NULL DEFAULT 'pending', -- pending | running | success | failure
    error       TEXT    NOT NULL DEFAULT '',
    created_at  TEXT    NOT NULL,
    finished_at TEXT,
    batch_id TEXT REFERENCES repository_import_batches(id) ON DELETE SET NULL,
    destination_scope TEXT NOT NULL DEFAULT '',
    destination_name TEXT NOT NULL DEFAULT ''
);

CREATE TABLE issue_board_cards (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    board_id   INTEGER NOT NULL REFERENCES issue_boards(id) ON DELETE CASCADE,
    column_id  INTEGER NOT NULL REFERENCES issue_board_columns(id) ON DELETE CASCADE,
    issue_id   INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    -- Lex-order within the column. We use sparse floats (1.0, 2.0, 3.0, ...)
    -- to allow inserting between two cards without renumbering. When the
    -- gap closes (any two adjacent positions differ by < 0.0001) the column
    -- is rebalanced.
    position   REAL    NOT NULL DEFAULT 0,
    updated_at TEXT    NOT NULL,
    UNIQUE (board_id, issue_id)
);

CREATE TABLE issue_board_columns (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    board_id   INTEGER NOT NULL REFERENCES issue_boards(id) ON DELETE CASCADE,
    title      TEXT    NOT NULL,
    -- Membership rule. Exactly one of:
    --   label_id IS NOT NULL → issues carrying this label appear here
    --   state    IN ('open','closed') → issues in this state appear here
    -- Both NULL means "manual placement only" — issues land via drag/drop and
    -- their column id is stored in issue_board_cards below.
    label_id   INTEGER REFERENCES labels(id) ON DELETE SET NULL,
    state      TEXT    NOT NULL DEFAULT '',
    -- Column order within the board. The first column (lowest position) is
    -- conventionally "Backlog"; the last is "Done".
    position   INTEGER NOT NULL DEFAULT 0,
    created_at TEXT    NOT NULL
);

CREATE TABLE issue_boards (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    UNIQUE (repo_id, name)
);

CREATE TABLE issue_comments (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    issue_id   INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    author_id  INTEGER NOT NULL REFERENCES users(id),
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL,
    github_key TEXT,
    github_author TEXT
);

CREATE TABLE issue_labels (
    issue_id INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (issue_id, label_id)
);

CREATE TABLE issues (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    number      INTEGER NOT NULL,
    title       TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    state       TEXT    NOT NULL DEFAULT 'open', -- 'open' | 'closed'
    author_id   INTEGER NOT NULL REFERENCES users(id),
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    closed_at   TEXT,
    milestone_id INTEGER REFERENCES milestones(id) ON DELETE SET NULL,
    github_key TEXT,
    github_author TEXT,
    assignee_id BIGINT REFERENCES users(id) ON DELETE SET NULL,
    estimate_minutes BIGINT NOT NULL DEFAULT 0 CHECK (estimate_minutes BETWEEN 0 AND 5256000),
    UNIQUE (repo_id, number)
);

CREATE TABLE job_logs (
    job_id    INTEGER NOT NULL REFERENCES jobs(id) ON DELETE CASCADE,
    seq       INTEGER NOT NULL,
    timestamp TEXT    NOT NULL,
    stream    TEXT    NOT NULL DEFAULT 'stdout', -- stdout | stderr | system
    line      TEXT    NOT NULL,
    PRIMARY KEY (job_id, seq)
);

CREATE TABLE jobs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    pipeline_id INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    image       TEXT    NOT NULL DEFAULT '',
    status      TEXT    NOT NULL DEFAULT 'pending',
    exit_code   INTEGER NOT NULL DEFAULT 0,
    started_at  TEXT,
    finished_at TEXT,
    needs TEXT NOT NULL DEFAULT '',
    matrix_key TEXT NOT NULL DEFAULT '',
    timeout_seconds INTEGER NOT NULL DEFAULT 0,
    runner_id   INTEGER REFERENCES runners(id) ON DELETE SET NULL,
    claimed_at  TEXT,
    labels TEXT NOT NULL DEFAULT '',
    manual_triggered INTEGER NOT NULL DEFAULT 0,
    runner_token_hash TEXT NOT NULL DEFAULT '',
    runner_lease_until INTEGER NOT NULL DEFAULT 0,
    runner_deployment_id INTEGER REFERENCES deployments(id) ON DELETE SET NULL,
    runner_service_level INTEGER NOT NULL DEFAULT 0
    CHECK (runner_service_level BETWEEN 0 AND 3)
);

CREATE TABLE labels (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    color       TEXT    NOT NULL DEFAULT '#7aa2ff',
    description TEXT    NOT NULL DEFAULT '',
    created_at  TEXT    NOT NULL,
    UNIQUE (repo_id, name)
);

CREATE TABLE lfs_objects (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    -- The LFS object id — always sha256(content). 64 hex chars.
    oid         TEXT    NOT NULL,
    size        INTEGER NOT NULL,
    -- Path relative to data_dir/lfs/<repo_id>. Format: <oid[:2]>/<oid>.
    -- Stored so we don't need to recompute the shard layout on every fetch.
    blob_path   TEXT    NOT NULL,
    created_at  TEXT    NOT NULL,
    -- Tracks when the object was last fetched. Used by future garbage-
    -- collection: objects with no recent fetch + no referencing commit
    -- can be pruned.
    last_used_at TEXT   NOT NULL,
    UNIQUE (repo_id, oid)
);

CREATE TABLE login_history (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    ts           TEXT    NOT NULL,
    ip           TEXT    NOT NULL DEFAULT '',
    user_agent   TEXT    NOT NULL DEFAULT '',
    method       TEXT    NOT NULL DEFAULT 'password', -- 'password' | 'oidc' | 'ldap' | 'totp' | 'recovery_code'
    success      INTEGER NOT NULL DEFAULT 1,
    fail_reason  TEXT    NOT NULL DEFAULT ''
);

CREATE TABLE merge_queue_entries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    pr_id INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    queued_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    target_branch TEXT NOT NULL,
    head_sha TEXT NOT NULL,
    base_sha TEXT NOT NULL DEFAULT '',
    candidate_sha TEXT NOT NULL DEFAULT '',
    workflow TEXT NOT NULL DEFAULT '',
    pipeline_id INTEGER REFERENCES pipelines(id) ON DELETE SET NULL,
    status TEXT NOT NULL DEFAULT 'queued' CHECK (status IN ('queued','checking','merged','failed','canceled')),
    reason TEXT NOT NULL DEFAULT '',
    created_at TEXT NOT NULL,
    checked_at TEXT NOT NULL DEFAULT '',
    started_at TEXT NOT NULL DEFAULT '',
    cleanup_pending INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE merge_queue_settings (
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    branch TEXT NOT NULL,
    workflow TEXT NOT NULL,
    dependency_scan_job TEXT NOT NULL DEFAULT '',
    sast_scan_job TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (repo_id, branch)
);

CREATE TABLE milestones (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id      INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    title        TEXT    NOT NULL,
    description  TEXT    NOT NULL DEFAULT '',
    state        TEXT    NOT NULL DEFAULT 'open',  -- 'open' | 'closed'
    due_at       TEXT,
    created_at   TEXT    NOT NULL,
    closed_at    TEXT,
    UNIQUE (repo_id, title)
);

CREATE TABLE notif_prefs (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    -- Per-event class flags (0=off, 1=on). Defaults match what users expect.
    pr_assigned       INTEGER NOT NULL DEFAULT 1,
    pr_review_request INTEGER NOT NULL DEFAULT 1,
    pr_comment        INTEGER NOT NULL DEFAULT 1,
    pr_merged         INTEGER NOT NULL DEFAULT 1,
    issue_assigned    INTEGER NOT NULL DEFAULT 1,
    issue_comment     INTEGER NOT NULL DEFAULT 1,
    issue_closed      INTEGER NOT NULL DEFAULT 0,  -- noisy by default off
    push              INTEGER NOT NULL DEFAULT 0,  -- only watchers care
    ci_failed         INTEGER NOT NULL DEFAULT 1,
    ci_succeeded      INTEGER NOT NULL DEFAULT 0,  -- noisy
    -- Email digest: 'off' | 'daily' | 'weekly'
    digest_cadence    TEXT NOT NULL DEFAULT 'off',
    updated_at        TEXT NOT NULL
);

CREATE TABLE notifications (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    repo_id    INTEGER REFERENCES repos(id) ON DELETE CASCADE,
    kind       TEXT    NOT NULL,
    summary    TEXT    NOT NULL,
    url        TEXT    NOT NULL DEFAULT '',
    created_at TEXT    NOT NULL,
    read_at    TEXT,
    mail_due_ms BIGINT,
    mail_attempts BIGINT NOT NULL DEFAULT 0,
    mail_status TEXT NOT NULL DEFAULT 'off',
    mail_actor_id BIGINT,
    mail_digest_ms BIGINT
);

CREATE TABLE npm_dist_tags (
    package_id INTEGER NOT NULL,
    tag TEXT NOT NULL,
    version TEXT NOT NULL,
    PRIMARY KEY (package_id, tag),
    FOREIGN KEY (package_id, version) REFERENCES package_versions(package_id, version) ON DELETE CASCADE
);

CREATE TABLE org_members (
    org_id     INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    role       TEXT    NOT NULL DEFAULT 'member', -- 'owner' | 'admin' | 'member'
    created_at TEXT    NOT NULL,
    PRIMARY KEY (org_id, user_id)
);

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

CREATE TABLE organization_usage_state (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    tracked_since_ms BIGINT NOT NULL
);

CREATE TABLE organization_usage_statements (
    org_id INTEGER NOT NULL,
    month TEXT NOT NULL,
    statement TEXT NOT NULL,
    PRIMARY KEY (org_id, month)
);

CREATE TABLE orgs (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    description TEXT    NOT NULL DEFAULT '',
    creator_id  INTEGER NOT NULL REFERENCES users(id) ON DELETE RESTRICT,
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    require_2fa            INTEGER NOT NULL DEFAULT 0,
    require_sso            INTEGER NOT NULL DEFAULT 0,
    allow_public_repos     INTEGER NOT NULL DEFAULT 1,
    allow_repo_creation    INTEGER NOT NULL DEFAULT 1,
    default_repo_visibility TEXT  NOT NULL DEFAULT 'private',
    allow_outside_collabs  INTEGER NOT NULL DEFAULT 1,
    parent_id INTEGER REFERENCES orgs(id) ON DELETE CASCADE,
    path TEXT NOT NULL DEFAULT '',
    storage_quota_bytes INTEGER NOT NULL DEFAULT 0 CHECK (storage_quota_bytes >= 0),
    secret_protection_mode TEXT NOT NULL DEFAULT 'disabled'
    CHECK (secret_protection_mode IN ('disabled', 'monitor', 'block'))
);

CREATE TABLE package_blobs (
    digest       TEXT    PRIMARY KEY,              -- "sha256:abc..." canonical form
    size         INTEGER NOT NULL,
    media_type   TEXT    NOT NULL DEFAULT '',      -- Docker layer / config media type
    refcount     INTEGER NOT NULL DEFAULT 1,
    created_at   TEXT    NOT NULL
);

CREATE TABLE package_uploaded_blobs (
    package_id INTEGER NOT NULL REFERENCES packages(id) ON DELETE CASCADE,
    digest TEXT NOT NULL REFERENCES package_blobs(digest) ON DELETE CASCADE,
    uploaded_at TEXT NOT NULL,
    PRIMARY KEY (package_id, digest)
);

CREATE TABLE package_uploads (
    uuid         TEXT    PRIMARY KEY,
    package_id   INTEGER REFERENCES packages(id) ON DELETE CASCADE,
    registry     TEXT    NOT NULL,
    started_at   TEXT    NOT NULL,
    bytes_written INTEGER NOT NULL DEFAULT 0,
    actor_id     INTEGER REFERENCES users(id) ON DELETE CASCADE
);

CREATE TABLE package_version_blobs (
    version_id INTEGER NOT NULL REFERENCES package_versions(id) ON DELETE CASCADE,
    digest TEXT NOT NULL REFERENCES package_blobs(digest) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('blob', 'manifest')),
    PRIMARY KEY (version_id, digest, kind)
);

CREATE TABLE package_versions (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    package_id   INTEGER NOT NULL REFERENCES packages(id) ON DELETE CASCADE,
    version      TEXT    NOT NULL,                 -- npm semver / Docker tag / Maven version / PyPI version
    digest       TEXT    NOT NULL DEFAULT '',      -- sha256:... for Docker manifest, file hash for others
    size         INTEGER NOT NULL DEFAULT 0,
    metadata     TEXT    NOT NULL DEFAULT '',      -- registry-specific JSON (npm package.json, manifest, etc.)
    uploaded_by  INTEGER REFERENCES users(id) ON DELETE SET NULL,
    uploaded_at  TEXT    NOT NULL,
    oci_scoped INTEGER NOT NULL DEFAULT 0,
    UNIQUE (package_id, version)
);

CREATE TABLE "packages" (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id     INTEGER REFERENCES users(id) ON DELETE CASCADE,
    org_id       INTEGER REFERENCES orgs(id) ON DELETE CASCADE,
    owner_login  TEXT NOT NULL,
    registry     TEXT NOT NULL,
    scope        TEXT NOT NULL DEFAULT '',
    name         TEXT NOT NULL,
    visibility   TEXT NOT NULL DEFAULT 'private',
    description  TEXT NOT NULL DEFAULT '',
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL,
    deleted_at   TEXT NOT NULL DEFAULT '',
    CHECK ((owner_id IS NULL) <> (org_id IS NULL)),
    UNIQUE (owner_login, registry, scope, name)
);

CREATE TABLE passkey_user_handles (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    handle TEXT NOT NULL UNIQUE
);

CREATE TABLE password_resets (
    token       TEXT PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at  TEXT NOT NULL,
    expires_at  TEXT NOT NULL,
    used_at     TEXT
);

CREATE TABLE pipeline_diagnoses (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    pipeline_id  INTEGER NOT NULL REFERENCES pipelines(id) ON DELETE CASCADE,
    -- Nullable because future diagnoses may run against the whole pipeline,
    -- not a single failing job (e.g. when 3 jobs failed together).
    job_id       INTEGER REFERENCES jobs(id) ON DELETE CASCADE,
    body         TEXT    NOT NULL,
    model        TEXT    NOT NULL DEFAULT '',
    created_at   TEXT    NOT NULL
);

CREATE TABLE pipelines (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id       INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    commit_sha    TEXT    NOT NULL,
    ref           TEXT    NOT NULL,
    workflow      TEXT    NOT NULL DEFAULT 'workflow.yaml',
    status        TEXT    NOT NULL DEFAULT 'pending', -- pending | running | success | failure | canceled
    trigger       TEXT    NOT NULL DEFAULT 'push',    -- push | pr | manual
    created_at    TEXT    NOT NULL,
    started_at    TEXT,
    finished_at   TEXT,
    dispatch_ready INTEGER NOT NULL DEFAULT 0,
    dispatch_token TEXT NOT NULL DEFAULT '',
    dispatch_until BIGINT NOT NULL DEFAULT 0,
    push_event_key TEXT,
    workflow_sha TEXT NOT NULL DEFAULT ''
);

CREATE TABLE pr_comments (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    pr_id      INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    author_id  INTEGER NOT NULL REFERENCES users(id),
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL,
    github_key TEXT,
    github_author TEXT
);

CREATE TABLE pr_labels (
    pr_id    INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    label_id INTEGER NOT NULL REFERENCES labels(id) ON DELETE CASCADE,
    PRIMARY KEY (pr_id, label_id)
);

CREATE TABLE pr_review_comments (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    pr_id      INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    author_id  INTEGER NOT NULL REFERENCES users(id),
    file       TEXT    NOT NULL,
    line       INTEGER NOT NULL,
    side       TEXT    NOT NULL DEFAULT 'new',
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL,
    start_line INTEGER NOT NULL DEFAULT 0,
    review_id INTEGER
    REFERENCES pr_reviews(id) ON DELETE SET NULL,
    resolved_at  TEXT,
    resolved_by  INTEGER
    REFERENCES users(id) ON DELETE SET NULL,
    head_sha TEXT NOT NULL DEFAULT ''
);

CREATE TABLE pr_review_dismissals (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    pr_id          INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    reviewer_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- dismissed_by is nullable: NULL means "the system dismissed this" (e.g.
    -- automatic stale-approval purge after a force-push); a real user id means
    -- "this person clicked Dismiss in the UI." Either case has a clear audit
    -- trail row.
    dismissed_by   INTEGER REFERENCES users(id) ON DELETE SET NULL,
    previous_state TEXT    NOT NULL,
    reason         TEXT    NOT NULL DEFAULT '',
    dismissed_at   TEXT    NOT NULL
);

CREATE TABLE pr_reviewers (
    pr_id     INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    user_id   INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    state     TEXT    NOT NULL DEFAULT 'pending',  -- 'pending' | 'approved' | 'changes_requested'
    requested_at TEXT NOT NULL,
    decided_at   TEXT,
    required_by_codeowners INTEGER NOT NULL DEFAULT 0,
    head_sha_when_decided  TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (pr_id, user_id)
);

CREATE TABLE pr_reviews (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    pr_id        INTEGER NOT NULL REFERENCES pull_requests(id) ON DELETE CASCADE,
    author_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    -- Verdict the reviewer assigned at submission time. NULL is not allowed
    -- — a reviewer must say *something* with their submission, even if it is
    -- the no-op verdict "comment".
    verdict      TEXT    NOT NULL CHECK (verdict IN ('approve', 'request_changes', 'comment')),
    -- Top-level review body. May be empty (only inline comments + verdict).
    body         TEXT    NOT NULL DEFAULT '',
    -- HEAD commit the reviewer saw. Letting the server record this prevents a
    -- malicious client from forging "I saw HEAD=X" claims; we set it from the
    -- PR's current state at submit time.
    head_sha     TEXT    NOT NULL DEFAULT '',
    submitted_at TEXT    NOT NULL
);

CREATE TABLE pull_requests (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id       INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    number        INTEGER NOT NULL,
    title         TEXT    NOT NULL,
    description   TEXT    NOT NULL DEFAULT '',
    source_branch TEXT    NOT NULL,
    target_branch TEXT    NOT NULL,
    state         TEXT    NOT NULL DEFAULT 'open', -- 'open' | 'merged' | 'closed'
    author_id     INTEGER NOT NULL REFERENCES users(id),
    merge_commit  TEXT,
    created_at    TEXT    NOT NULL,
    updated_at    TEXT    NOT NULL,
    closed_at     TEXT,
    milestone_id INTEGER REFERENCES milestones(id) ON DELETE SET NULL,
    is_draft INTEGER NOT NULL DEFAULT 0,
    source_repo_id INTEGER REFERENCES repos(id) ON DELETE SET NULL,
    auto_merge_enabled INTEGER NOT NULL DEFAULT 0,
    auto_merge_style TEXT NOT NULL DEFAULT '',
    auto_merge_by INTEGER REFERENCES users(id) ON DELETE SET NULL,
    auto_merge_title TEXT NOT NULL DEFAULT '',
    auto_merge_body  TEXT NOT NULL DEFAULT '',
    auto_merge_armed_at TEXT,
    auto_merge_armed_head_sha TEXT NOT NULL DEFAULT '',
    merge_event_id TEXT NOT NULL DEFAULT '',
    github_key TEXT,
    github_author TEXT,
    github_base_sha TEXT,
    github_head_sha TEXT,
    UNIQUE (repo_id, number)
);

CREATE TABLE push_mirror_event_receipts (
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    event_id TEXT NOT NULL,
    PRIMARY KEY (repo_id, event_id)
) WITHOUT ROWID;

CREATE TABLE reactions (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    target_kind TEXT    NOT NULL,
    target_id   INTEGER NOT NULL,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    emoji       TEXT    NOT NULL,         -- '+1' | '-1' | 'heart' | 'tada' | 'rocket' | 'eyes' | 'confused' | 'laugh'
    created_at  TEXT    NOT NULL,
    UNIQUE (target_kind, target_id, user_id, emoji)
);

CREATE TABLE registry_scrub_checkpoint (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    last_digest TEXT NOT NULL DEFAULT ''
);

CREATE TABLE registry_tokens (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    token_hash   TEXT    NOT NULL UNIQUE,
    name         TEXT    NOT NULL,
    scope        TEXT    NOT NULL DEFAULT 'read:packages,write:packages',
    last_used_at TEXT    NOT NULL DEFAULT '',
    created_at   TEXT    NOT NULL,
    expires_at   TEXT    NOT NULL DEFAULT ''       -- empty = no expiry
);

CREATE TABLE release_asset_deletions (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    release_id BIGINT NOT NULL,
    storage_path TEXT NOT NULL,
    retry_at BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE release_assets (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    release_id   INTEGER NOT NULL REFERENCES releases(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    size_bytes   INTEGER NOT NULL,
    content_type TEXT    NOT NULL DEFAULT 'application/octet-stream',
    storage_path TEXT    NOT NULL,           -- relative to data dir
    download_count INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT    NOT NULL
);

CREATE TABLE releases (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    tag         TEXT    NOT NULL,           -- e.g. "v1.0.0"
    name        TEXT    NOT NULL,           -- display title
    body        TEXT    NOT NULL DEFAULT '',
    is_draft    INTEGER NOT NULL DEFAULT 0,
    is_prerelease INTEGER NOT NULL DEFAULT 0,
    author_id   INTEGER NOT NULL REFERENCES users(id),
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    github_key TEXT,
    github_author TEXT,
    UNIQUE (repo_id, tag)
);

CREATE TABLE repo_collaborators (
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    perm       TEXT    NOT NULL DEFAULT 'write', -- 'read' | 'write' | 'admin'
    created_at TEXT    NOT NULL,
    PRIMARY KEY (repo_id, user_id)
);

CREATE TABLE repo_contributors (
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    email      TEXT    NOT NULL,
    name       TEXT    NOT NULL,
    user_id    INTEGER REFERENCES users(id) ON DELETE SET NULL,
    commits    INTEGER NOT NULL DEFAULT 0,
    last_seen  TEXT    NOT NULL,
    PRIMARY KEY (repo_id, email)
);

CREATE TABLE repo_counters (
    repo_id INTEGER PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    next_pr      INTEGER NOT NULL DEFAULT 1,
    next_issue   INTEGER NOT NULL DEFAULT 1
);

CREATE TABLE repo_health (
    repo_id      INTEGER PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    last_fsck_at TEXT    NOT NULL DEFAULT '',
    last_fsck_ok INTEGER NOT NULL DEFAULT 1,
    last_fsck_msg TEXT   NOT NULL DEFAULT '',
    last_scrub_at TEXT   NOT NULL DEFAULT '',
    needs_attention INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE repo_push_mirrors (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    url TEXT NOT NULL,
    username TEXT NOT NULL DEFAULT '',
    credential TEXT NOT NULL DEFAULT '',
    enabled INTEGER NOT NULL DEFAULT 1,
    prune_deleted INTEGER NOT NULL DEFAULT 0,
    overwrite_diverged INTEGER NOT NULL DEFAULT 0,
    status TEXT NOT NULL DEFAULT 'pending',
    last_error TEXT NOT NULL DEFAULT '',
    last_started_at TEXT NOT NULL DEFAULT '',
    last_success_at TEXT NOT NULL DEFAULT '',
    due_at_ms INTEGER NOT NULL DEFAULT 0,
    requested_generation INTEGER NOT NULL DEFAULT 1,
    completed_generation INTEGER NOT NULL DEFAULT 0,
    failures INTEGER NOT NULL DEFAULT 0,
    last_push_event TEXT NOT NULL DEFAULT '',
    synced_refs TEXT NOT NULL DEFAULT '{}',
    UNIQUE (repo_id, url)
);

CREATE TABLE repo_secret_protection (
    repo_id INTEGER PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    mode TEXT NOT NULL CHECK (mode IN ('monitor', 'block'))
);

CREATE TABLE repo_topics (
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    topic   TEXT    NOT NULL,
    PRIMARY KEY (repo_id, topic)
);

CREATE TABLE "repos" (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    is_private INTEGER NOT NULL DEFAULT 1,
    default_branch TEXT NOT NULL DEFAULT 'main',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    is_archived INTEGER NOT NULL DEFAULT 0,
    parent_id INTEGER REFERENCES repos(id) ON DELETE SET NULL,
    wiki_enabled INTEGER NOT NULL DEFAULT 1,
    org_id INTEGER REFERENCES orgs(id) ON DELETE RESTRICT,
    license_spdx TEXT NOT NULL DEFAULT '',
    license_path TEXT NOT NULL DEFAULT '',
    deleted_at TEXT NOT NULL DEFAULT '',
    size_bytes INTEGER NOT NULL DEFAULT 0,
    quota_bytes INTEGER NOT NULL DEFAULT 0
);

CREATE TABLE repository_import_batches (
    id          TEXT PRIMARY KEY,
    lease_until INTEGER NOT NULL
);

CREATE TABLE runners (
    id             INTEGER PRIMARY KEY AUTOINCREMENT,
    -- Scope of the runner: NULL repo_id + NULL org_id means "instance-wide".
    -- Non-NULL repo_id means "repo-scoped". Org-scoped runners are a future
    -- extension; the column is here so we don't need a third migration when
    -- that lands.
    repo_id        INTEGER REFERENCES repos(id) ON DELETE CASCADE,
    org_id         INTEGER REFERENCES orgs(id) ON DELETE CASCADE,
    name           TEXT    NOT NULL,
    -- Argon2id hash of the registration token. The plaintext is shown to the
    -- admin exactly once during registration, never stored.
    token_hash     TEXT    NOT NULL,
    -- Comma-separated labels: "linux,x64,arm,macos,gpu". Jobs with
    -- `runs-on: [self-hosted, linux, arm]` match runners whose labels
    -- contain all of (self-hosted, linux, arm).
    labels         TEXT    NOT NULL DEFAULT '',
    -- Status string: "online" (heartbeat within heartbeat_grace), "offline"
    -- (no heartbeat for > heartbeat_grace), "disabled" (admin disabled).
    -- We deliberately don't compute this at write time — the API derives it
    -- from last_seen on read.
    last_seen      TEXT,
    -- Set to NULL when the runner is healthy. Non-NULL means "disabled, with
    -- this reason" — used by admin UI to show why a runner won't be picked.
    disabled_reason TEXT,
    created_at     TEXT    NOT NULL,
    executor TEXT NOT NULL DEFAULT 'external'
    CHECK (executor IN ('external', 'docker', 'shell'))
);

CREATE TABLE saml_login_state (
    provider TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('request', 'assertion')),
    state_id TEXT NOT NULL,
    expires_at BIGINT NOT NULL,
    return_to TEXT NOT NULL DEFAULT '',
    link_token TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (provider, kind, state_id)
);

CREATE TABLE sast_reports (
    job_id INTEGER PRIMARY KEY REFERENCES jobs(id) ON DELETE CASCADE,
    attempt_token_hash TEXT NOT NULL,
    content_digest TEXT NOT NULL,
    scanner TEXT NOT NULL,
    scanned_files INTEGER NOT NULL CHECK (scanned_files >= 0),
    complete INTEGER NOT NULL CHECK (complete IN (0, 1) AND (complete = 0 OR scanned_files > 0)),
    finding_count INTEGER NOT NULL CHECK (finding_count >= 0),
    findings TEXT NOT NULL,
    created_at TEXT NOT NULL
);

CREATE TABLE saved_replies (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title      TEXT    NOT NULL,
    body       TEXT    NOT NULL,
    created_at TEXT    NOT NULL,
    UNIQUE (user_id, title)
);

CREATE TABLE scheduled_runs (
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    schedule   TEXT    NOT NULL,                -- the cron expression as written
    last_at    TEXT    NOT NULL,
    PRIMARY KEY (repo_id, schedule)
);

CREATE TABLE secret_history_findings (
    repo_id INTEGER NOT NULL REFERENCES secret_history_scans(repo_id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    object_id TEXT NOT NULL,
    rule TEXT NOT NULL,
    kind TEXT NOT NULL,
    line INTEGER NOT NULL,
    PRIMARY KEY(repo_id, generation, object_id)
);

CREATE TABLE secret_history_scans (
    repo_id INTEGER PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL DEFAULT 1,
    actor_id INTEGER REFERENCES users(id) ON DELETE SET NULL,
    status TEXT NOT NULL CHECK (status IN ('queued','running','complete','partial','failed','canceled')),
    total_objects INTEGER NOT NULL DEFAULT 0,
    checked_objects INTEGER NOT NULL DEFAULT 0,
    skipped_objects INTEGER NOT NULL DEFAULT 0,
    finding_count INTEGER NOT NULL DEFAULT 0,
    reason TEXT NOT NULL DEFAULT '',
    requested_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    snapshot_at TEXT NOT NULL DEFAULT '',
    finished_at TEXT NOT NULL DEFAULT '',
    cleanup_pending INTEGER NOT NULL DEFAULT 0 CHECK (cleanup_pending IN (0,1))
);

CREATE TABLE sessions (
    token       TEXT PRIMARY KEY,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at  TEXT NOT NULL,
    expires_at  TEXT NOT NULL,
    last_seen_at TEXT,
    ip TEXT NOT NULL DEFAULT '',
    user_agent TEXT NOT NULL DEFAULT ''
);

CREATE TABLE site_settings (
    id              INTEGER PRIMARY KEY CHECK (id = 1),
    maintenance     INTEGER NOT NULL DEFAULT 0,
    maintenance_msg TEXT    NOT NULL DEFAULT 'The site is undergoing maintenance.',
    updated_at      TEXT    NOT NULL,
    allow_registration INTEGER NOT NULL DEFAULT 0,
    default_repo_private INTEGER NOT NULL DEFAULT 1,
    site_name TEXT NOT NULL DEFAULT '',
    require_2fa_global INTEGER NOT NULL DEFAULT 0,
    backup_encrypted   INTEGER NOT NULL DEFAULT 0,
    smtp_config TEXT NOT NULL DEFAULT '',
    smtp_revision BIGINT NOT NULL DEFAULT 0
);

CREATE TABLE ssh_keys (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title        TEXT    NOT NULL,
    fingerprint  TEXT    NOT NULL UNIQUE,
    public_key   TEXT    NOT NULL,
    created_at   TEXT    NOT NULL,
    last_used_at TEXT
);

CREATE TABLE sso_providers (
    id              INTEGER PRIMARY KEY AUTOINCREMENT,
    kind            TEXT    NOT NULL,                       -- 'oidc' or 'saml'
    name            TEXT    NOT NULL,                       -- url-safe slug, e.g. 'okta'
    display_name    TEXT    NOT NULL DEFAULT '',
    -- Encrypted JSON blob of the per-kind config:
    --   oidc: {issuer, client_id, client_secret, scopes}
    --   saml: {entity_id, idp_metadata_url, idp_metadata_xml, sp_cert_pem, sp_key_pem}
    -- Encryption uses the engine's CI secret key (AES-GCM) when configured;
    -- otherwise stored as plain JSON (deployment-without-key fallback).
    config_blob     BLOB    NOT NULL,
    is_encrypted    INTEGER NOT NULL DEFAULT 0,
    created_at      TEXT    NOT NULL,
    updated_at      TEXT    NOT NULL,
    revision TEXT NOT NULL DEFAULT '',
    UNIQUE (kind, name)
);

CREATE TABLE sso_subject_owners (
    kind TEXT NOT NULL,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (kind, issuer, subject)
);

CREATE TABLE stars (
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    created_at TEXT    NOT NULL,
    PRIMARY KEY (user_id, repo_id)
);

CREATE TABLE storage_jobs (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind         TEXT    NOT NULL,           -- 'scrub' | 'orphan_gc' | 'log_prune' | 'artifact_prune' | 'backup' | 'trash_purge' | 'fsck'
    started_at   TEXT    NOT NULL,
    finished_at  TEXT    NOT NULL DEFAULT '',
    status       TEXT    NOT NULL DEFAULT 'running',  -- 'running' | 'ok' | 'failed'
    items_seen   INTEGER NOT NULL DEFAULT 0,
    items_acted  INTEGER NOT NULL DEFAULT 0,
    notes        TEXT    NOT NULL DEFAULT ''           -- error message or summary
);

CREATE TABLE storage_upload_reservations (
    id TEXT PRIMARY KEY,
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    org_id INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    expires_at INTEGER NOT NULL
);

CREATE TABLE tag_protections (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    pattern TEXT NOT NULL,
    allowed_to_create TEXT NOT NULL CHECK (allowed_to_create IN ('administrators', 'writers', 'nobody')),
    created_at TEXT NOT NULL,
    UNIQUE (repo_id, pattern)
);

CREATE TABLE tokens (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    token_hash   TEXT    NOT NULL UNIQUE,
    scopes       TEXT    NOT NULL DEFAULT 'repo',
    created_at   TEXT    NOT NULL,
    last_used_at TEXT,
    expires_at INTEGER
);

CREATE TABLE totp_recovery_codes (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    code_hash   TEXT NOT NULL,
    used_at     TEXT,
    created_at  TEXT NOT NULL
);

CREATE TABLE user_passkeys (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    rp_id TEXT NOT NULL,
    credential_id TEXT NOT NULL,
    name TEXT NOT NULL,
    credential TEXT NOT NULL,
    revision INTEGER NOT NULL DEFAULT 0,
    created_at TEXT NOT NULL,
    last_used_at TEXT NOT NULL DEFAULT '',
    UNIQUE (rp_id, credential_id)
);

CREATE TABLE users (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    username     TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    email        TEXT    NOT NULL UNIQUE COLLATE NOCASE,
    password_hash TEXT   NOT NULL,
    is_admin     INTEGER NOT NULL DEFAULT 0,
    created_at   TEXT    NOT NULL,
    updated_at   TEXT    NOT NULL,
    totp_secret TEXT NOT NULL DEFAULT '',
    totp_enabled INTEGER NOT NULL DEFAULT 0,
    email_verified_at TEXT,
    last_login_at TEXT,
    auth_source TEXT NOT NULL DEFAULT 'local',
    deleted_at TEXT NOT NULL DEFAULT '',
    quota_bytes INTEGER NOT NULL DEFAULT 0,
    retired_at TEXT NOT NULL DEFAULT ''
);

CREATE TABLE watches (
    user_id    INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    created_at TEXT    NOT NULL,
    PRIMARY KEY (user_id, repo_id)
);

CREATE TABLE webhook_deliveries (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    webhook_id   INTEGER NOT NULL REFERENCES webhooks(id) ON DELETE CASCADE,
    repo_id      INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    event        TEXT NOT NULL,
    payload      TEXT NOT NULL,
    status       TEXT NOT NULL DEFAULT 'pending',
    attempts     INTEGER NOT NULL DEFAULT 0,
    attempt_max  INTEGER NOT NULL DEFAULT 5,
    next_run_at  TEXT NOT NULL,
    last_status  INTEGER NOT NULL DEFAULT 0,
    last_error   TEXT NOT NULL DEFAULT '',
    created_at   TEXT NOT NULL,
    finished_at  TEXT,
    lease_token TEXT NOT NULL DEFAULT '',
    lease_until_ms BIGINT NOT NULL DEFAULT 0,
    push_event_key TEXT
);

CREATE TABLE webhooks (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id    INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    url        TEXT    NOT NULL,
    secret     TEXT    NOT NULL DEFAULT '',
    events     TEXT    NOT NULL DEFAULT 'push,pr,issue,pipeline',
    active     INTEGER NOT NULL DEFAULT 1,
    created_at TEXT    NOT NULL,
    last_status INTEGER NOT NULL DEFAULT 0,
    last_at     TEXT,
    transformer TEXT NOT NULL DEFAULT 'raw'
);

CREATE TABLE epics (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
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
    id INTEGER PRIMARY KEY AUTOINCREMENT,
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

-- Full-text search

CREATE VIRTUAL TABLE entity_index USING fts5(
    kind UNINDEXED,    -- 'user' | 'repo'
    id UNINDEXED,
    name,
    description,
    tokenize = 'unicode61'
);

CREATE VIRTUAL TABLE file_index USING fts5(
    repo_id UNINDEXED,
    ref UNINDEXED,
    path,
    content,
    tokenize = 'unicode61'
);

-- Views

CREATE VIEW namespace_workspaces AS
WITH RECURSIVE org_roots(org_id, root_id) AS (
    SELECT id, id FROM orgs WHERE parent_id IS NULL
    UNION ALL
    SELECT child.id, org_roots.root_id
    FROM orgs child JOIN org_roots ON child.parent_id = org_roots.org_id
)
SELECT 'personal:' || CAST(id AS TEXT) AS workspace_id, 'personal' AS kind, id AS owner_id, id AS namespace_id
FROM users
UNION ALL
SELECT 'org:' || CAST(root_id AS TEXT), 'organization', root_id, org_id FROM org_roots;

CREATE VIEW repository_workspaces AS
SELECT r.id AS repo_id, 'personal:' || CAST(r.owner_id AS TEXT) AS workspace_id,
       'personal' AS kind, r.owner_id
FROM repos r WHERE r.org_id IS NULL
UNION ALL
SELECT r.id, n.workspace_id, n.kind, n.owner_id
FROM repos r JOIN namespace_workspaces n ON n.kind = 'organization' AND n.namespace_id = r.org_id;

CREATE VIEW searchable_entities AS
SELECT 'repo' AS kind, r.id, COALESCE(o.name, u.username) || '/' || r.name AS name, r.description
FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
WHERE r.deleted_at = ''
UNION ALL
SELECT 'user', id, username, '' FROM users WHERE deleted_at = '' AND retired_at = '';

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

CREATE INDEX idx_activity_repo ON activity_log(repo_id, created_at DESC);

CREATE INDEX idx_activity_actor ON activity_log(actor_id, created_at DESC);

CREATE UNIQUE INDEX idx_activity_push_event ON activity_log(push_event_key);

CREATE INDEX alert_deliveries_alert_idx ON alert_deliveries(alert_id, id);

CREATE INDEX alert_deliveries_due_idx ON alert_deliveries(available_at_ms, id);

CREATE INDEX idx_alerts_enabled ON alerts(enabled);

CREATE INDEX idx_audit_ts          ON audit_events(ts DESC);

CREATE INDEX idx_audit_actor       ON audit_events(actor_id, ts DESC);

CREATE INDEX idx_audit_target      ON audit_events(target_type, target_id, ts DESC);

CREATE INDEX idx_audit_action      ON audit_events(action, ts DESC);

CREATE INDEX audit_sink_deliveries_event_idx ON audit_sink_deliveries(event_id);

CREATE INDEX audit_sink_deliveries_available_idx ON audit_sink_deliveries(available_at_ms, id);

CREATE INDEX idx_auth_challenge_expiry ON auth_challenges(expires_at_ms);

CREATE INDEX idx_auth_challenge_user ON auth_challenges(user_id);

CREATE INDEX idx_mirror_target_ts ON backup_mirror_runs(target, started_at DESC);

CREATE INDEX idx_protect_repo ON branch_protections(repo_id);

CREATE INDEX idx_ci_artifact_deletions_due ON ci_artifact_deletions(next_attempt_at, id);

CREATE INDEX idx_artifact_pending_cleanup
    ON ci_artifact_pending_objects (cleanup_after, upload_id);

CREATE INDEX idx_artifacts_pipeline ON ci_artifacts(pipeline_id);

CREATE INDEX idx_ci_cache_repo_key ON ci_cache(repo_id, cache_key);

CREATE INDEX idx_ci_cache_lru      ON ci_cache(last_used_at);

CREATE INDEX idx_ci_cache_blob_path ON ci_cache(blob_path);

CREATE INDEX idx_ci_cache_ref_scope ON ci_cache(repo_id, ref_scope, version_hash, cache_key);

CREATE INDEX idx_ci_cache_blob_retry ON ci_cache_blob_deletions(retry_at, blob_path);

CREATE INDEX idx_ci_workspace_dispatch_order ON ci_workspace_dispatch(last_pipeline_dispatch, workspace_id);

CREATE INDEX idx_code_embeddings_repo ON code_embeddings(repo_id);

CREATE INDEX idx_code_embeddings_model ON code_embeddings (repo_id, model, dim);

CREATE INDEX idx_dependency_reports_created ON dependency_reports(created_at);

CREATE INDEX idx_dependency_rescans_due ON dependency_rescans(due_at, job_id);

CREATE INDEX idx_deployments_repo ON deployments(repo_id, created_at DESC);

CREATE INDEX idx_deployments_env  ON deployments(environment_id, created_at DESC);

CREATE INDEX idx_deployments_state ON deployments(state) WHERE state IN ('pending', 'in_progress');

CREATE INDEX idx_environments_repo ON environments(repo_id);

CREATE INDEX idx_gpg_key_issuer_handle ON gpg_key_issuers(handle, gpg_key_id);

CREATE INDEX idx_gpg_user ON gpg_keys(user_id);

CREATE INDEX idx_identities_user ON identities(user_id);

CREATE INDEX idx_imports_user ON imports(user_id, created_at DESC);

CREATE INDEX idx_imports_batch ON imports(batch_id);

CREATE UNIQUE INDEX idx_imports_active_destination ON imports(destination_scope, destination_name)
    WHERE destination_scope <> '' AND status IN ('pending', 'running');

CREATE INDEX idx_issue_board_cards_col ON issue_board_cards(column_id, position);

CREATE INDEX idx_issue_board_columns_board ON issue_board_columns(board_id, position);

CREATE INDEX idx_issue_boards_repo ON issue_boards(repo_id);

CREATE INDEX idx_issue_comments_issue ON issue_comments(issue_id);

CREATE INDEX idx_issues_repo_state ON issues(repo_id, state);

CREATE INDEX idx_jobs_pipeline ON jobs(pipeline_id);

CREATE INDEX idx_jobs_runner ON jobs(runner_id);

CREATE INDEX idx_jobs_status_labels ON jobs(status, labels);

CREATE INDEX idx_jobs_runner_lease ON jobs(runner_lease_until)
    WHERE status = 'running' AND (runner_id IS NOT NULL OR runner_token_hash <> '');

CREATE INDEX idx_jobs_runner_token ON jobs(runner_token_hash) WHERE runner_token_hash <> '';

CREATE INDEX idx_workspace_runner_leases ON jobs(pipeline_id)
WHERE status = 'running' AND runner_id IS NOT NULL;

CREATE INDEX idx_labels_repo ON labels(repo_id);

CREATE INDEX idx_lfs_objects_repo ON lfs_objects(repo_id);

CREATE INDEX idx_lfs_objects_lru  ON lfs_objects(last_used_at);

CREATE INDEX idx_login_history_user ON login_history(user_id, ts DESC);

CREATE UNIQUE INDEX idx_merge_queue_active_pr ON merge_queue_entries(pr_id) WHERE status IN ('queued','checking');

CREATE INDEX idx_merge_queue_active_branch ON merge_queue_entries(repo_id, target_branch, id) WHERE status IN ('queued','checking');

CREATE INDEX idx_merge_queue_check ON merge_queue_entries(checked_at, id) WHERE status IN ('queued','checking') OR cleanup_pending = 1;

CREATE INDEX idx_merge_queue_history ON merge_queue_entries(repo_id, target_branch, id DESC);

CREATE INDEX idx_merge_queue_pr ON merge_queue_entries(pr_id, id DESC);

CREATE INDEX idx_milestones_repo ON milestones(repo_id);

CREATE INDEX idx_notif_user_unread ON notifications(user_id, read_at);

CREATE INDEX npm_dist_tags_version ON npm_dist_tags(package_id, version);

CREATE INDEX idx_org_members_user ON org_members(user_id);

CREATE UNIQUE INDEX idx_org_ci_active_job ON organization_ci_attempts(job_id) WHERE finished_ms IS NULL;

CREATE INDEX idx_org_ci_active_pipeline ON organization_ci_attempts(pipeline_id) WHERE finished_ms IS NULL AND executor = 'local';

CREATE INDEX idx_org_ci_usage_period ON organization_ci_attempts(org_id, started_ms, finished_ms);

CREATE INDEX idx_org_ci_finished ON organization_ci_attempts(finished_ms) WHERE finished_ms IS NOT NULL;

CREATE INDEX idx_org_storage_samples_day ON organization_storage_samples(day_ms);

CREATE UNIQUE INDEX idx_orgs_path ON orgs(path);

CREATE INDEX idx_orgs_parent ON orgs(parent_id);

CREATE INDEX idx_package_uploaded_blobs_digest ON package_uploaded_blobs(digest);

CREATE INDEX idx_package_uploaded_blobs_expiry ON package_uploaded_blobs(uploaded_at);

CREATE INDEX idx_package_version_blobs_digest ON package_version_blobs(digest, kind, version_id);

CREATE INDEX idx_package_versions_pkg ON package_versions(package_id, uploaded_at DESC);

CREATE INDEX idx_package_version_digest ON package_versions(package_id, digest);

CREATE INDEX idx_package_version_blob_digest ON package_versions(digest);

CREATE INDEX idx_packages_owner ON packages(owner_id, registry);

CREATE INDEX idx_packages_lookup ON packages(registry, owner_login, name);

CREATE INDEX idx_packages_org ON packages(org_id);

CREATE INDEX idx_pwreset_user ON password_resets(user_id);

CREATE INDEX idx_pipeline_diagnoses_pipeline ON pipeline_diagnoses(pipeline_id, created_at);

CREATE INDEX idx_pipelines_repo ON pipelines(repo_id, created_at DESC);

CREATE INDEX idx_pipelines_commit_history ON pipelines(commit_sha, repo_id, id DESC);

CREATE INDEX idx_pipelines_dispatch_ready ON pipelines(dispatch_ready, id)
WHERE status IN ('pending', 'running', 'awaiting_approval');

CREATE INDEX idx_pipelines_dispatch_until ON pipelines(dispatch_until)
WHERE dispatch_until > 0 AND status IN ('pending', 'running', 'awaiting_approval');

CREATE INDEX idx_pipeline_active_leases_by_repo ON pipelines(repo_id, dispatch_until)
WHERE dispatch_until > 0 AND status IN ('pending', 'running', 'awaiting_approval');

CREATE INDEX idx_pipeline_dispatch_by_repo ON pipelines(repo_id, dispatch_ready, id)
WHERE status IN ('pending', 'running', 'awaiting_approval');

CREATE UNIQUE INDEX idx_pipeline_push_event ON pipelines(push_event_key);

CREATE INDEX idx_pipelines_auto_merge_workflow_runs
    ON pipelines (repo_id, commit_sha, ref, trigger, workflow, created_at DESC, id DESC)
    WHERE trigger IN ('push', 'pull_request');

CREATE INDEX idx_pr_comments_pr ON pr_comments(pr_id);

CREATE INDEX idx_pr_review_pr ON pr_review_comments(pr_id);

CREATE INDEX idx_pr_review_file ON pr_review_comments(pr_id, file, line);

CREATE INDEX idx_pr_review_comments_review
    ON pr_review_comments(review_id);

CREATE INDEX idx_pr_review_comments_resolved
    ON pr_review_comments(pr_id, resolved_at);

CREATE INDEX idx_pr_review_dismissals_pr ON pr_review_dismissals(pr_id);

CREATE INDEX idx_pr_reviews_pr ON pr_reviews(pr_id, submitted_at);

CREATE INDEX idx_pr_reviews_author ON pr_reviews(author_id);

CREATE INDEX idx_pr_repo_state ON pull_requests(repo_id, state);

CREATE INDEX idx_pull_requests_automerge
    ON pull_requests(auto_merge_enabled, state)
    WHERE auto_merge_enabled = 1 AND state = 'open';

CREATE INDEX idx_open_pr_source_ci ON pull_requests(repo_id, source_branch)
WHERE state = 'open' AND source_repo_id IS NULL;

CREATE INDEX idx_reactions_target ON reactions(target_kind, target_id);

CREATE INDEX idx_registry_tokens_user ON registry_tokens(user_id);

CREATE INDEX idx_assets_release ON release_assets(release_id);

CREATE INDEX idx_releases_repo ON releases(repo_id);

CREATE INDEX idx_collab_user ON repo_collaborators(user_id);

CREATE INDEX idx_repo_contributors_user ON repo_contributors(user_id);

CREATE INDEX idx_repo_push_mirror_due ON repo_push_mirrors(enabled, due_at_ms, id);

CREATE INDEX idx_repo_topics_topic ON repo_topics(topic);

CREATE INDEX idx_repos_owner ON repos(owner_id);

CREATE INDEX idx_repos_deleted ON repos(deleted_at);

CREATE UNIQUE INDEX idx_repos_personal_namespace_name ON repos(owner_id, LOWER(name)) WHERE org_id IS NULL;

CREATE UNIQUE INDEX idx_repos_org_namespace_name ON repos(org_id, LOWER(name)) WHERE org_id IS NOT NULL;

CREATE INDEX idx_import_batches_lease ON repository_import_batches(lease_until);

CREATE INDEX idx_runners_repo  ON runners(repo_id);

CREATE INDEX idx_runners_org   ON runners(org_id);

CREATE INDEX idx_runners_seen  ON runners(last_seen);

CREATE UNIQUE INDEX idx_runners_token ON runners(token_hash);

CREATE INDEX saml_login_state_expiration ON saml_login_state (expires_at);

CREATE INDEX idx_sast_reports_created ON sast_reports(created_at);

CREATE INDEX idx_saved_user ON saved_replies(user_id);

CREATE INDEX idx_secret_history_work ON secret_history_scans(updated_at, repo_id)
    WHERE status IN ('queued','running') OR cleanup_pending = 1;

CREATE INDEX idx_sessions_user ON sessions(user_id);

CREATE INDEX idx_ssh_keys_user ON ssh_keys(user_id);

CREATE INDEX idx_sso_providers_kind ON sso_providers(kind);

CREATE INDEX idx_sso_subject_owners_user ON sso_subject_owners(user_id);

CREATE INDEX idx_stars_repo ON stars(repo_id);

CREATE INDEX idx_storage_jobs_kind ON storage_jobs(kind, started_at DESC);

CREATE INDEX idx_storage_upload_reservations_org ON storage_upload_reservations(org_id, expires_at);

CREATE INDEX idx_storage_upload_reservations_repo ON storage_upload_reservations(repo_id, expires_at);

CREATE INDEX idx_storage_upload_reservations_expiry ON storage_upload_reservations(expires_at);

CREATE INDEX idx_tokens_user ON tokens(user_id);

CREATE INDEX idx_recov_user ON totp_recovery_codes(user_id);

CREATE INDEX idx_user_passkeys ON user_passkeys(user_id, id);

CREATE INDEX idx_users_deleted    ON users(deleted_at);

CREATE INDEX idx_wd_pending ON webhook_deliveries(status, next_run_at);

CREATE INDEX idx_wd_webhook ON webhook_deliveries(webhook_id, created_at DESC);

CREATE UNIQUE INDEX idx_webhook_push_event ON webhook_deliveries(webhook_id, push_event_key);

CREATE INDEX idx_webhooks_repo ON webhooks(repo_id);

-- Triggers

-- Preserve creation order for triggers that share a table and event.
CREATE TRIGGER enqueue_release_asset_deletion AFTER DELETE ON release_assets
BEGIN
    INSERT INTO release_asset_deletions (release_id, storage_path)
    VALUES (OLD.release_id, OLD.storage_path);
END;

CREATE TRIGGER enqueue_ci_cache_blob_delete AFTER DELETE ON ci_cache
BEGIN
    INSERT INTO ci_cache_blob_deletions (blob_path, repo_id) VALUES (OLD.blob_path, OLD.repo_id)
    ON CONFLICT (blob_path) DO NOTHING;
END;

CREATE TRIGGER enqueue_ci_cache_blob_replace AFTER UPDATE OF blob_path ON ci_cache
WHEN OLD.blob_path <> NEW.blob_path
BEGIN
    INSERT INTO ci_cache_blob_deletions (blob_path, repo_id) VALUES (OLD.blob_path, OLD.repo_id)
    ON CONFLICT (blob_path) DO NOTHING;
END;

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

CREATE TRIGGER audit_sink_enqueue AFTER INSERT ON audit_events
WHEN NEW.action <> ''
BEGIN
    INSERT INTO audit_sink_deliveries (sink_id, event_id, generation)
    SELECT id, NEW.id, delivery_generation FROM audit_sinks WHERE enabled <> 0 ORDER BY id;
END;

CREATE TRIGGER audit_sink_clear_pending AFTER UPDATE OF kind, target, enabled, secret, filter ON audit_sinks
WHEN OLD.kind <> NEW.kind OR OLD.target <> NEW.target OR OLD.enabled <> NEW.enabled
    OR OLD.secret <> NEW.secret OR OLD.filter <> NEW.filter
BEGIN
    UPDATE audit_sinks SET delivery_generation = OLD.delivery_generation + 1 WHERE id = NEW.id;
    DELETE FROM audit_sink_deliveries WHERE sink_id = NEW.id;
END;

CREATE TRIGGER search_repo_insert AFTER INSERT ON repos BEGIN
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT id, kind, id, name, description FROM searchable_entities WHERE kind = 'repo' AND id = NEW.id;
END;

CREATE TRIGGER search_repo_update AFTER UPDATE OF owner_id, org_id, name, description, deleted_at ON repos BEGIN
    DELETE FROM entity_index WHERE rowid = OLD.id;
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT id, kind, id, name, description FROM searchable_entities WHERE kind = 'repo' AND id = NEW.id;
END;

CREATE TRIGGER search_repo_delete AFTER DELETE ON repos BEGIN
    DELETE FROM entity_index WHERE rowid = OLD.id;
END;

CREATE TRIGGER search_user_insert AFTER INSERT ON users BEGIN
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT -id, kind, id, name, description FROM searchable_entities WHERE kind = 'user' AND id = NEW.id;
END;

CREATE TRIGGER search_user_update AFTER UPDATE OF username, deleted_at, retired_at ON users BEGIN
    DELETE FROM entity_index WHERE rowid = -OLD.id;
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT -id, kind, id, name, description FROM searchable_entities WHERE kind = 'user' AND id = NEW.id;
END;

CREATE TRIGGER search_user_delete AFTER DELETE ON users BEGIN
    DELETE FROM entity_index WHERE rowid = -OLD.id;
END;

CREATE TRIGGER search_user_namespace AFTER UPDATE OF username ON users
WHEN NEW.username COLLATE BINARY <> OLD.username COLLATE BINARY BEGIN
    DELETE FROM entity_index WHERE rowid IN (SELECT id FROM repos WHERE owner_id = NEW.id AND org_id IS NULL);
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT id, kind, id, name, description FROM searchable_entities
    WHERE kind = 'repo' AND id IN (SELECT id FROM repos WHERE owner_id = NEW.id AND org_id IS NULL);
END;

CREATE TRIGGER search_org_namespace AFTER UPDATE OF name ON orgs
WHEN NEW.name COLLATE BINARY <> OLD.name COLLATE BINARY BEGIN
    DELETE FROM entity_index WHERE rowid IN (SELECT id FROM repos WHERE org_id = NEW.id);
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT id, kind, id, name, description FROM searchable_entities
    WHERE kind = 'repo' AND id IN (SELECT id FROM repos WHERE org_id = NEW.id);
END;

CREATE TRIGGER reserve_user_namespace_on_insert BEFORE INSERT ON users
WHEN EXISTS (SELECT 1 FROM orgs WHERE name = NEW.username)
BEGIN
    SELECT RAISE(ABORT, 'namespace already in use');
END;

CREATE TRIGGER reserve_user_namespace_on_rename BEFORE UPDATE OF username ON users
WHEN NEW.username <> OLD.username COLLATE NOCASE
    AND EXISTS (SELECT 1 FROM orgs WHERE name = NEW.username)
BEGIN
    SELECT RAISE(ABORT, 'namespace already in use');
END;

CREATE TRIGGER reserve_org_namespace_on_insert BEFORE INSERT ON orgs
WHEN EXISTS (SELECT 1 FROM users WHERE username = NEW.name)
BEGIN
    SELECT RAISE(ABORT, 'namespace already in use');
END;

CREATE TRIGGER reserve_org_namespace_on_rename BEFORE UPDATE OF name ON orgs
WHEN NEW.name <> OLD.name COLLATE NOCASE
    AND EXISTS (SELECT 1 FROM users WHERE username = NEW.name)
BEGIN
    SELECT RAISE(ABORT, 'namespace already in use');
END;

CREATE TRIGGER alert_clear_pending AFTER UPDATE OF metric, op, threshold, webhook_url, transformer, enabled ON alerts
WHEN OLD.metric <> NEW.metric OR OLD.op <> NEW.op OR OLD.threshold <> NEW.threshold
    OR OLD.webhook_url <> NEW.webhook_url OR OLD.transformer <> NEW.transformer
    OR OLD.enabled <> NEW.enabled
BEGIN
    UPDATE alerts SET evaluation_revision = NEW.evaluation_revision + 1 WHERE id = NEW.id;
    DELETE FROM alert_deliveries WHERE alert_id = NEW.id;
END;

-- Initial settings and background worker state

INSERT INTO site_settings (id, maintenance, maintenance_msg, updated_at)
VALUES (1, 0, 'The site is undergoing maintenance.', '');

INSERT INTO alert_evaluator (id) VALUES (1);

INSERT INTO organization_usage_state (id, tracked_since_ms)
VALUES (1, CAST(ROUND(unixepoch('now', 'subsec') * 1000) AS BIGINT));

INSERT INTO registry_scrub_checkpoint (id) VALUES (1);

-- Start the repository and package counters at zero.
INSERT INTO sqlite_sequence (name, seq) VALUES ('repos', 0), ('packages', 0);
