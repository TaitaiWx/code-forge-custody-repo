CREATE TABLE npm_dist_tags (
    package_id INTEGER NOT NULL,
    tag TEXT NOT NULL,
    version TEXT NOT NULL,
    PRIMARY KEY (package_id, tag),
    FOREIGN KEY (package_id, version) REFERENCES package_versions(package_id, version) ON DELETE CASCADE
);
CREATE INDEX npm_dist_tags_version ON npm_dist_tags(package_id, version);
