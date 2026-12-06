ALTER TABLE identities ADD COLUMN issuer TEXT NOT NULL DEFAULT '';
ALTER TABLE identities ADD COLUMN revoked_at TEXT NOT NULL DEFAULT '';
ALTER TABLE saml_login_state ADD COLUMN link_token TEXT NOT NULL DEFAULT '';

CREATE TABLE sso_subject_owners (
    kind TEXT NOT NULL,
    issuer TEXT NOT NULL,
    subject TEXT NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    PRIMARY KEY (kind, issuer, subject)
);
CREATE INDEX idx_sso_subject_owners_user ON sso_subject_owners(user_id);
