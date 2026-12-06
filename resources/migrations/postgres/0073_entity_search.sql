-- Keep writers out of the source tables between the backfill and trigger installation.
LOCK TABLE orgs, users, repos IN SHARE ROW EXCLUSIVE MODE;

CREATE VIEW searchable_entities AS
SELECT 'repo'::text AS kind, r.id, COALESCE(o.name, u.username)::text || '/' || r.name AS name, r.description
FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
WHERE r.deleted_at = ''
UNION ALL
SELECT 'user', id, username::text, '' FROM users WHERE deleted_at = '' AND retired_at = '';

DELETE FROM entity_index;
DROP INDEX idx_entity_index_kind_id;
CREATE UNIQUE INDEX idx_entity_index_kind_id ON entity_index(kind, id);

-- The offline SQLite importer also uses this after loading the source tables.
CREATE FUNCTION rebuild_entity_search() RETURNS void LANGUAGE sql AS $$
    DELETE FROM entity_index;
    INSERT INTO entity_index(kind, id, name, description)
    SELECT kind, id, name, description FROM searchable_entities;
$$;
SELECT rebuild_entity_search();

CREATE FUNCTION sync_search_entity() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    source_id bigint := CASE WHEN TG_OP = 'DELETE' THEN OLD.id ELSE NEW.id END;
BEGIN
    DELETE FROM entity_index e WHERE e.kind = TG_ARGV[0] AND e.id = source_id;
    INSERT INTO entity_index(kind, id, name, description)
    SELECT e.kind, e.id, e.name, e.description FROM searchable_entities e
    WHERE e.kind = TG_ARGV[0] AND e.id = source_id;
    RETURN NULL;
END;
$$;

CREATE TRIGGER search_repo_change
AFTER INSERT OR UPDATE OF owner_id, org_id, name, description, deleted_at OR DELETE ON repos
FOR EACH ROW EXECUTE FUNCTION sync_search_entity('repo');
CREATE TRIGGER search_user_change
AFTER INSERT OR UPDATE OF username, deleted_at, retired_at OR DELETE ON users
FOR EACH ROW EXECUTE FUNCTION sync_search_entity('user');

CREATE FUNCTION sync_search_namespace() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    UPDATE entity_index e SET name = source.name
    FROM searchable_entities source JOIN repos r ON source.kind = 'repo' AND r.id = source.id
    WHERE e.kind = 'repo' AND e.id = r.id
        AND ((TG_TABLE_NAME = 'users' AND r.owner_id = NEW.id AND r.org_id IS NULL)
             OR (TG_TABLE_NAME = 'orgs' AND r.org_id = NEW.id));
    RETURN NULL;
END;
$$;

CREATE TRIGGER search_user_namespace AFTER UPDATE OF username ON users
FOR EACH ROW WHEN (NEW.username::text IS DISTINCT FROM OLD.username::text)
EXECUTE FUNCTION sync_search_namespace();
CREATE TRIGGER search_org_namespace AFTER UPDATE OF name ON orgs
FOR EACH ROW WHEN (NEW.name::text IS DISTINCT FROM OLD.name::text)
EXECUTE FUNCTION sync_search_namespace();
