CREATE INDEX idx_repos_org ON repos(org_id) WHERE org_id IS NOT NULL;

-- PostgreSQL parses a qualified repository name as a file path. Index the
-- namespace and name separately so either is discoverable by its own terms.
ALTER TABLE entity_index DROP COLUMN fts;
ALTER TABLE entity_index ADD COLUMN fts tsvector GENERATED ALWAYS AS (
    to_tsvector('simple', CASE WHEN kind = 'repo' THEN translate(name, '/', ' ') ELSE name END || ' ' || description)
) STORED;
CREATE INDEX idx_entity_index_fts ON entity_index USING gin (fts);
