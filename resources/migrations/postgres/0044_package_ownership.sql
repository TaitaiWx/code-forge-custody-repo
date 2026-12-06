ALTER TABLE packages ALTER COLUMN owner_id DROP NOT NULL;
ALTER TABLE packages ADD COLUMN org_id BIGINT REFERENCES orgs(id) ON DELETE CASCADE;
ALTER TABLE packages ADD CHECK ((owner_id IS NULL) <> (org_id IS NULL));
CREATE INDEX idx_packages_org ON packages(org_id);

ALTER TABLE package_versions ADD COLUMN oci_scoped INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_package_version_digest ON package_versions(package_id, digest);

CREATE TABLE package_version_blobs (
    version_id BIGINT NOT NULL REFERENCES package_versions(id) ON DELETE CASCADE,
    digest TEXT NOT NULL REFERENCES package_blobs(digest) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('blob', 'manifest')),
    PRIMARY KEY (version_id, digest, kind)
);
CREATE INDEX idx_package_version_blobs_digest ON package_version_blobs(digest, kind, version_id);

CREATE TABLE package_uploaded_blobs (
    package_id BIGINT NOT NULL REFERENCES packages(id) ON DELETE CASCADE,
    digest TEXT NOT NULL REFERENCES package_blobs(digest) ON DELETE CASCADE,
    uploaded_at TEXT NOT NULL,
    PRIMARY KEY (package_id, digest)
);
CREATE INDEX idx_package_uploaded_blobs_digest ON package_uploaded_blobs(digest);
CREATE INDEX idx_package_uploaded_blobs_expiry ON package_uploaded_blobs(uploaded_at);
