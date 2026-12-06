-- Index organization repository lookups. SQLite FTS5 already tokenizes '/'
-- as a separator between the namespace and the repository's name.
CREATE INDEX idx_repos_org ON repos(org_id) WHERE org_id IS NOT NULL;
