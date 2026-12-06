CREATE TABLE saml_login_state (
    provider TEXT NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('request', 'assertion')),
    state_id TEXT NOT NULL,
    expires_at BIGINT NOT NULL,
    return_to TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (provider, kind, state_id)
);

CREATE INDEX saml_login_state_expiration ON saml_login_state (expires_at);
