-- Round 21: enterprise auth (OIDC + LDAP) + webhook transformers + CODEOWNERS metadata.

-- External identity links — one user can be linked to multiple OIDC providers
-- and to LDAP. UNIQUE on (provider, sub) makes login lookup O(1).
CREATE TABLE IF NOT EXISTS identities (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    user_id     INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    provider    TEXT    NOT NULL,        -- 'oidc:keycloak' | 'ldap' | 'saml:...'
    sub         TEXT    NOT NULL,        -- provider's stable user id (oidc 'sub' / LDAP DN)
    email       TEXT    NOT NULL DEFAULT '',
    created_at  TEXT    NOT NULL,
    UNIQUE (provider, sub)
);
CREATE INDEX IF NOT EXISTS idx_identities_user ON identities(user_id);

-- Webhook payload transformer: 'raw' (default), 'slack', 'dingtalk', 'feishu'.
-- Applied at delivery time so the same forged event reaches the destination
-- in the format that destination expects.
ALTER TABLE webhooks ADD COLUMN transformer TEXT NOT NULL DEFAULT 'raw';

-- Track that a user was auto-provisioned by LDAP/OIDC (for admin display
-- and to distinguish from local-password accounts during password reset).
ALTER TABLE users ADD COLUMN auth_source TEXT NOT NULL DEFAULT 'local';
