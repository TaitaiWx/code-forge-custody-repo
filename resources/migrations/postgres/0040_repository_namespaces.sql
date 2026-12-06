CREATE UNIQUE INDEX idx_repos_personal_namespace_name ON repos(owner_id, LOWER(name COLLATE "C")) WHERE org_id IS NULL;
CREATE UNIQUE INDEX idx_repos_org_namespace_name ON repos(org_id, LOWER(name COLLATE "C")) WHERE org_id IS NOT NULL;

ALTER TABLE repos DROP CONSTRAINT repos_owner_id_name_key;
ALTER TABLE repos DROP CONSTRAINT repos_org_id_fkey;
ALTER TABLE repos ADD CONSTRAINT repos_org_id_fkey FOREIGN KEY (org_id) REFERENCES orgs(id) ON DELETE RESTRICT;

-- The unique organization namespace index also covers org_id lookups.
DROP INDEX idx_repos_org;
