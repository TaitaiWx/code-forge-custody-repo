-- Round 30: SSO admin runtime
--
-- Until now, SAML/OIDC providers were configured via environment variables at
-- boot — the IT team had to edit FORGED_OIDC_PROVIDERS and restart. This adds
-- a DB-backed provider registry that the admin UI can CRUD without restarting,
-- so an enterprise can plug Okta / Keycloak / Azure AD without ops involvement.
--
-- Boot-time env-var providers still work and live alongside DB providers; if a
-- name collides, env wins (admins explicitly configured it).

CREATE TABLE IF NOT EXISTS sso_providers (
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
    UNIQUE (kind, name)
);
CREATE INDEX IF NOT EXISTS idx_sso_providers_kind ON sso_providers(kind);
