-- Round 6: PR drafts, 2FA, GPG verification cache, maintenance mode, search indexes for users+repos.

ALTER TABLE pull_requests ADD COLUMN is_draft BIGINT NOT NULL DEFAULT 0;

ALTER TABLE users ADD COLUMN totp_secret TEXT NOT NULL DEFAULT '';
ALTER TABLE users ADD COLUMN totp_enabled BIGINT NOT NULL DEFAULT 0;

-- GPG/SSH signature verification cache (avoid re-verifying same commit on every read).
CREATE TABLE IF NOT EXISTS commit_signatures (
    repo_id     BIGINT NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    commit_sha  TEXT    NOT NULL,
    verified    BIGINT NOT NULL DEFAULT 0,
    signer      TEXT    NOT NULL DEFAULT '',  -- email/keyid/etc that signed
    method      TEXT    NOT NULL DEFAULT '',  -- 'gpg' | 'ssh' | ''
    checked_at  TEXT    NOT NULL,
    PRIMARY KEY (repo_id, commit_sha)
);

-- User-uploaded GPG public keys (for verifying commits).
CREATE TABLE IF NOT EXISTS gpg_keys (
    id          BIGSERIAL PRIMARY KEY,
    user_id     BIGINT NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    key_id      TEXT    NOT NULL,             -- 16-char hex (long key id)
    fingerprint TEXT    NOT NULL UNIQUE,
    public_key  TEXT    NOT NULL,             -- ASCII-armored
    emails      TEXT    NOT NULL DEFAULT '',  -- comma-separated identity emails
    created_at  TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_gpg_user ON gpg_keys(user_id);

-- A single-row table for site-wide settings (maintenance mode).
CREATE TABLE IF NOT EXISTS site_settings (
    id              BIGINT PRIMARY KEY CHECK (id = 1),
    maintenance     BIGINT NOT NULL DEFAULT 0,
    maintenance_msg TEXT    NOT NULL DEFAULT 'The site is undergoing maintenance.',
    updated_at      TEXT    NOT NULL
);
INSERT INTO site_settings (id, maintenance, maintenance_msg, updated_at)
VALUES (1, 0, 'The site is undergoing maintenance.', '')
ON CONFLICT DO NOTHING;

-- Site-wide search: users and repos go into a separate FTS5 virtual table for cheap nav search.
-- Postgres: plain table + generated tsvector (see file_index in 0003).
CREATE TABLE IF NOT EXISTS entity_index (
    kind        TEXT   NOT NULL,    -- 'user' | 'repo'
    id          BIGINT NOT NULL,
    name        TEXT   NOT NULL DEFAULT '',
    description TEXT   NOT NULL DEFAULT '',
    fts         tsvector GENERATED ALWAYS AS (
        to_tsvector('simple', coalesce(name, '') || ' ' || coalesce(description, ''))
    ) STORED
);
CREATE INDEX IF NOT EXISTS idx_entity_index_fts ON entity_index USING gin (fts);
CREATE INDEX IF NOT EXISTS idx_entity_index_kind_id ON entity_index(kind, id);
