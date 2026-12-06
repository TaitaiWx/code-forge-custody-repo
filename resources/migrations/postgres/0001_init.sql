-- forged schema. Versioned via schema_version table.
-- All TIMESTAMP columns store UTC ISO8601 strings (TEXT).
--
-- Postgres twin of ../0001_init.sql. Type mapping applied to every file in
-- this directory: INTEGER -> BIGINT (SQLite integers are 64-bit),
-- INTEGER PRIMARY KEY AUTOINCREMENT -> BIGSERIAL PRIMARY KEY, BLOB -> BYTEA,
-- REAL -> DOUBLE PRECISION, TEXT COLLATE NOCASE -> CITEXT. Booleans stay
-- 0/1 BIGINT so the Go code is dialect-blind. Keep version numbers in sync
-- with the SQLite set (enforced by TestMigrations_PostgresParity).

-- citext gives case-insensitive equality/uniqueness, matching SQLite's
-- COLLATE NOCASE on users.username / users.email / orgs.name. It is a
-- "trusted" extension (PG13+): the database owner may create it.
CREATE EXTENSION IF NOT EXISTS citext;

CREATE TABLE IF NOT EXISTS schema_version (
    version BIGINT PRIMARY KEY
);

CREATE TABLE IF NOT EXISTS users (
    id           BIGSERIAL PRIMARY KEY,
    username     CITEXT    NOT NULL UNIQUE,
    email        CITEXT    NOT NULL UNIQUE,
    password_hash TEXT   NOT NULL,
    is_admin     BIGINT NOT NULL DEFAULT 0,
    created_at   TEXT    NOT NULL,
    updated_at   TEXT    NOT NULL
);

CREATE TABLE IF NOT EXISTS ssh_keys (
    id           BIGSERIAL PRIMARY KEY,
    user_id      BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    title        TEXT    NOT NULL,
    fingerprint  TEXT    NOT NULL UNIQUE,
    public_key   TEXT    NOT NULL,
    created_at   TEXT    NOT NULL,
    last_used_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_ssh_keys_user ON ssh_keys(user_id);

CREATE TABLE IF NOT EXISTS repos (
    id           BIGSERIAL PRIMARY KEY,
    owner_id     BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    description  TEXT    NOT NULL DEFAULT '',
    is_private   BIGINT NOT NULL DEFAULT 1,
    default_branch TEXT  NOT NULL DEFAULT 'main',
    created_at   TEXT    NOT NULL,
    updated_at   TEXT    NOT NULL,
    UNIQUE (owner_id, name)
);
CREATE INDEX IF NOT EXISTS idx_repos_owner ON repos(owner_id);

CREATE TABLE IF NOT EXISTS sessions (
    token       TEXT PRIMARY KEY,
    user_id     BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at  TEXT NOT NULL,
    expires_at  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_sessions_user ON sessions(user_id);

CREATE TABLE IF NOT EXISTS tokens (
    id           BIGSERIAL PRIMARY KEY,
    user_id      BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name         TEXT    NOT NULL,
    token_hash   TEXT    NOT NULL UNIQUE,
    scopes       TEXT    NOT NULL DEFAULT 'repo',
    created_at   TEXT    NOT NULL,
    last_used_at TEXT
);
CREATE INDEX IF NOT EXISTS idx_tokens_user ON tokens(user_id);
