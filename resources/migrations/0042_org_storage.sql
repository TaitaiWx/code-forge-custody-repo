ALTER TABLE orgs ADD COLUMN storage_quota_bytes INTEGER NOT NULL DEFAULT 0 CHECK (storage_quota_bytes >= 0);

CREATE TABLE storage_upload_reservations (
    id TEXT PRIMARY KEY,
    repo_id INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    org_id INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    size_bytes INTEGER NOT NULL CHECK (size_bytes >= 0),
    expires_at INTEGER NOT NULL
);

CREATE INDEX idx_storage_upload_reservations_org ON storage_upload_reservations(org_id, expires_at);
CREATE INDEX idx_storage_upload_reservations_repo ON storage_upload_reservations(repo_id, expires_at);
CREATE INDEX idx_storage_upload_reservations_expiry ON storage_upload_reservations(expires_at);
