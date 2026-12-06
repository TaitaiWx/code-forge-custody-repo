CREATE TABLE passkey_user_handles (
    user_id INTEGER PRIMARY KEY REFERENCES users(id) ON DELETE CASCADE,
    handle TEXT NOT NULL UNIQUE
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
CREATE INDEX idx_user_passkeys ON user_passkeys(user_id, id);

CREATE TABLE auth_challenges (
    token_hash TEXT PRIMARY KEY,
    kind TEXT NOT NULL,
    binding TEXT NOT NULL,
    user_id INTEGER REFERENCES users(id) ON DELETE CASCADE,
    payload TEXT NOT NULL,
    expires_at_ms INTEGER NOT NULL,
    UNIQUE (kind, binding)
);
CREATE INDEX idx_auth_challenge_expiry ON auth_challenges(expires_at_ms);
CREATE INDEX idx_auth_challenge_user ON auth_challenges(user_id);
