-- Round 29: enterprise hardening — Environments + Deployments + SAML identities.

-- ---------- Environments ----------
--
-- Per-repo named deployment targets ("staging", "production", "preview-pr-42").
-- Optional protection: require manual approval, restrict to specific branches.

CREATE TABLE IF NOT EXISTS environments (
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
CREATE INDEX IF NOT EXISTS idx_environments_repo ON environments(repo_id);

-- ---------- Deployments ----------
--
-- One row per (env, commit, attempt). Tracks the lifecycle of a single deploy.
-- Created by:
--   - GitHub Actions YAML `environment: production` triggers an automatic row
--   - manual via API (POST /repos/x/y/environments/{env}/deployments)
-- Updated by:
--   - the deploy job (calls back with status)
--   - manual approver (state: pending → approved/rejected)

CREATE TABLE IF NOT EXISTS deployments (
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
    finished_at     TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_deployments_repo ON deployments(repo_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_deployments_env  ON deployments(environment_id, created_at DESC);
CREATE INDEX IF NOT EXISTS idx_deployments_state ON deployments(state) WHERE state IN ('pending', 'in_progress');

-- ---------- SAML identities ----------
--
-- Round 25 added OIDC + LDAP via the `identities` table. SAML reuses the same
-- table — just stores rows with provider='saml:<idp-name>' and sub=NameID.
-- No schema change needed here; this comment documents the convention.
