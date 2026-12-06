-- sqlite: rebuild referenced table
CREATE TABLE packages_rebuilt (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id     INTEGER REFERENCES users(id) ON DELETE CASCADE,
    org_id       INTEGER REFERENCES orgs(id) ON DELETE CASCADE,
    owner_login  TEXT NOT NULL,
    registry     TEXT NOT NULL,
    scope        TEXT NOT NULL DEFAULT '',
    name         TEXT NOT NULL,
    visibility   TEXT NOT NULL DEFAULT 'private',
    description  TEXT NOT NULL DEFAULT '',
    created_at   TEXT NOT NULL,
    updated_at   TEXT NOT NULL,
    deleted_at   TEXT NOT NULL DEFAULT '',
    CHECK ((owner_id IS NULL) <> (org_id IS NULL)),
    UNIQUE (owner_login, registry, scope, name)
);

INSERT INTO packages_rebuilt (id, owner_id, owner_login, registry, scope, name, visibility, description, created_at, updated_at, deleted_at)
SELECT id, owner_id, owner_login, registry, scope, name, visibility, description, created_at, updated_at, deleted_at FROM packages;

INSERT INTO sqlite_sequence (name, seq)
SELECT 'packages_rebuilt', seq FROM sqlite_sequence WHERE name = 'packages'
  AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'packages_rebuilt');
UPDATE sqlite_sequence SET seq = MAX(seq, COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'packages'), 0))
WHERE name = 'packages_rebuilt';

DROP TABLE packages;
ALTER TABLE packages_rebuilt RENAME TO packages;

CREATE INDEX idx_packages_owner ON packages(owner_id, registry);
CREATE INDEX idx_packages_lookup ON packages(registry, owner_login, name);
CREATE INDEX idx_packages_org ON packages(org_id);

ALTER TABLE package_versions ADD COLUMN oci_scoped INTEGER NOT NULL DEFAULT 0;
CREATE INDEX idx_package_version_digest ON package_versions(package_id, digest);

CREATE TABLE package_version_blobs (
    version_id INTEGER NOT NULL REFERENCES package_versions(id) ON DELETE CASCADE,
    digest TEXT NOT NULL REFERENCES package_blobs(digest) ON DELETE CASCADE,
    kind TEXT NOT NULL CHECK (kind IN ('blob', 'manifest')),
    PRIMARY KEY (version_id, digest, kind)
);
CREATE INDEX idx_package_version_blobs_digest ON package_version_blobs(digest, kind, version_id);

CREATE TABLE package_uploaded_blobs (
    package_id INTEGER NOT NULL REFERENCES packages(id) ON DELETE CASCADE,
    digest TEXT NOT NULL REFERENCES package_blobs(digest) ON DELETE CASCADE,
    uploaded_at TEXT NOT NULL,
    PRIMARY KEY (package_id, digest)
);
CREATE INDEX idx_package_uploaded_blobs_digest ON package_uploaded_blobs(digest);
CREATE INDEX idx_package_uploaded_blobs_expiry ON package_uploaded_blobs(uploaded_at);
