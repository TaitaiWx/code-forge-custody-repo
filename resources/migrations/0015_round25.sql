-- Round 25: enterprise hardening — org policies, session metadata, login history,
-- audit sinks, backup encryption flag.

-- ---------- Organization policies ----------
--
-- Per-org enforcement knobs. NULL/0 = inherit site default; 1 = enforced.
-- Leaving most as INTEGER (0/1) for cheap reads + indexable, with TEXT for
-- multi-valued things like "default_visibility".

ALTER TABLE orgs ADD COLUMN require_2fa            INTEGER NOT NULL DEFAULT 0;
ALTER TABLE orgs ADD COLUMN require_sso            INTEGER NOT NULL DEFAULT 0;
ALTER TABLE orgs ADD COLUMN allow_public_repos     INTEGER NOT NULL DEFAULT 1;
ALTER TABLE orgs ADD COLUMN allow_repo_creation    INTEGER NOT NULL DEFAULT 1;
ALTER TABLE orgs ADD COLUMN default_repo_visibility TEXT  NOT NULL DEFAULT 'private';  -- 'private' | 'public'
ALTER TABLE orgs ADD COLUMN allow_outside_collabs  INTEGER NOT NULL DEFAULT 1;

-- (sessions.ip / .user_agent / .last_seen_at already added in 0009_round11.sql)

-- ---------- Login history (separate table — sessions can expire/be deleted) ----------

CREATE TABLE IF NOT EXISTS login_history (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id      INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    ts           TEXT    NOT NULL,
    ip           TEXT    NOT NULL DEFAULT '',
    user_agent   TEXT    NOT NULL DEFAULT '',
    method       TEXT    NOT NULL DEFAULT 'password', -- 'password' | 'oidc' | 'ldap' | 'totp' | 'recovery_code'
    success      INTEGER NOT NULL DEFAULT 1,
    fail_reason  TEXT    NOT NULL DEFAULT ''
);
CREATE INDEX IF NOT EXISTS idx_login_history_user ON login_history(user_id, ts DESC);

-- ---------- Audit sinks ----------
--
-- Configurable downstream targets the audit emitter pushes events to. Each
-- row = one sink. Admin manages via /admin/audit-sinks. Failures are logged
-- but never block the audited action.

CREATE TABLE IF NOT EXISTS audit_sinks (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    kind         TEXT    NOT NULL,     -- 'file' | 'syslog' | 'webhook'
    target       TEXT    NOT NULL,     -- file path / "udp://host:514" / "https://hook.example.com/..."
    enabled      INTEGER NOT NULL DEFAULT 1,
    secret       TEXT    NOT NULL DEFAULT '',  -- HMAC key (webhook) or token (syslog tag)
    filter       TEXT    NOT NULL DEFAULT '',  -- comma-separated action prefixes; '' = all
    created_at   TEXT    NOT NULL,
    last_ok_at   TEXT    NOT NULL DEFAULT '',
    last_err_at  TEXT    NOT NULL DEFAULT '',
    last_err_msg TEXT    NOT NULL DEFAULT ''
);

-- ---------- Site-wide settings: 2FA enforcement, backup encryption acknowledgment ----------

-- site_settings already exists; add the columns.
ALTER TABLE site_settings ADD COLUMN require_2fa_global INTEGER NOT NULL DEFAULT 0;
ALTER TABLE site_settings ADD COLUMN backup_encrypted   INTEGER NOT NULL DEFAULT 0;
