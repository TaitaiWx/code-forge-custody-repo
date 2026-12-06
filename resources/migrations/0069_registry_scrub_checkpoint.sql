CREATE TABLE registry_scrub_checkpoint (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    last_digest TEXT NOT NULL DEFAULT ''
);
INSERT INTO registry_scrub_checkpoint (id) VALUES (1);
CREATE INDEX idx_package_version_blob_digest ON package_versions(digest);
