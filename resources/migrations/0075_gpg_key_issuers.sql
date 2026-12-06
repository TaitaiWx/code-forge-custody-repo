CREATE TABLE gpg_key_issuers (
    gpg_key_id INTEGER NOT NULL REFERENCES gpg_keys(id) ON DELETE CASCADE,
    handle TEXT NOT NULL,
    PRIMARY KEY (gpg_key_id, handle)
);

CREATE INDEX idx_gpg_key_issuer_handle ON gpg_key_issuers(handle, gpg_key_id);
