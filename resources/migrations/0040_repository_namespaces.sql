-- sqlite: rebuild referenced table
DROP VIEW repository_workspaces;

CREATE TABLE repos_rebuilt (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    owner_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    is_private INTEGER NOT NULL DEFAULT 1,
    default_branch TEXT NOT NULL DEFAULT 'main',
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    is_archived INTEGER NOT NULL DEFAULT 0,
    parent_id INTEGER REFERENCES repos(id) ON DELETE SET NULL,
    wiki_enabled INTEGER NOT NULL DEFAULT 1,
    org_id INTEGER REFERENCES orgs(id) ON DELETE RESTRICT,
    license_spdx TEXT NOT NULL DEFAULT '',
    license_path TEXT NOT NULL DEFAULT '',
    deleted_at TEXT NOT NULL DEFAULT '',
    size_bytes INTEGER NOT NULL DEFAULT 0,
    quota_bytes INTEGER NOT NULL DEFAULT 0
);

INSERT INTO repos_rebuilt (
    id, owner_id, name, description, is_private, default_branch, created_at, updated_at,
    is_archived, parent_id, wiki_enabled, org_id, license_spdx, license_path, deleted_at, size_bytes, quota_bytes
)
SELECT id, owner_id, name, description, is_private, default_branch, created_at, updated_at,
       is_archived, parent_id, wiki_enabled, org_id, license_spdx, license_path, deleted_at, size_bytes, quota_bytes
FROM repos;

-- Preserve the high-water mark even if the newest repositories were deleted.
INSERT INTO sqlite_sequence (name, seq)
SELECT 'repos_rebuilt', seq FROM sqlite_sequence WHERE name = 'repos'
  AND NOT EXISTS (SELECT 1 FROM sqlite_sequence WHERE name = 'repos_rebuilt');
UPDATE sqlite_sequence SET seq = MAX(seq, COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'repos'), 0))
WHERE name = 'repos_rebuilt';

DROP TABLE repos;
ALTER TABLE repos_rebuilt RENAME TO repos;

CREATE INDEX idx_repos_owner ON repos(owner_id);
CREATE INDEX idx_repos_deleted ON repos(deleted_at);
CREATE UNIQUE INDEX idx_repos_personal_namespace_name ON repos(owner_id, LOWER(name)) WHERE org_id IS NULL;
CREATE UNIQUE INDEX idx_repos_org_namespace_name ON repos(org_id, LOWER(name)) WHERE org_id IS NOT NULL;

CREATE VIEW repository_workspaces AS
SELECT r.id AS repo_id, 'personal:' || CAST(r.owner_id AS TEXT) AS workspace_id,
       'personal' AS kind, r.owner_id
FROM repos r WHERE r.org_id IS NULL
UNION ALL
SELECT r.id, n.workspace_id, n.kind, n.owner_id
FROM repos r JOIN namespace_workspaces n ON n.kind = 'organization' AND n.namespace_id = r.org_id;
