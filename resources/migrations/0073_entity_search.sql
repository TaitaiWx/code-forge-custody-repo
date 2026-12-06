-- The search index is derived from active accounts and current repository metadata.
CREATE VIEW searchable_entities AS
SELECT 'repo' AS kind, r.id, COALESCE(o.name, u.username) || '/' || r.name AS name, r.description
FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
WHERE r.deleted_at = ''
UNION ALL
SELECT 'user', id, username, '' FROM users WHERE deleted_at = '' AND retired_at = '';

-- Stable row IDs avoid scanning FTS5 on every update. Both source IDs are positive.
DELETE FROM entity_index;
INSERT INTO entity_index(rowid, kind, id, name, description)
SELECT CASE kind WHEN 'repo' THEN id ELSE -id END, kind, id, name, description
FROM searchable_entities;

CREATE TRIGGER search_repo_insert AFTER INSERT ON repos BEGIN
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT id, kind, id, name, description FROM searchable_entities WHERE kind = 'repo' AND id = NEW.id;
END;
CREATE TRIGGER search_repo_update AFTER UPDATE OF owner_id, org_id, name, description, deleted_at ON repos BEGIN
    DELETE FROM entity_index WHERE rowid = OLD.id;
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT id, kind, id, name, description FROM searchable_entities WHERE kind = 'repo' AND id = NEW.id;
END;
CREATE TRIGGER search_repo_delete AFTER DELETE ON repos BEGIN
    DELETE FROM entity_index WHERE rowid = OLD.id;
END;

CREATE TRIGGER search_user_insert AFTER INSERT ON users BEGIN
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT -id, kind, id, name, description FROM searchable_entities WHERE kind = 'user' AND id = NEW.id;
END;
CREATE TRIGGER search_user_update AFTER UPDATE OF username, deleted_at, retired_at ON users BEGIN
    DELETE FROM entity_index WHERE rowid = -OLD.id;
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT -id, kind, id, name, description FROM searchable_entities WHERE kind = 'user' AND id = NEW.id;
END;
CREATE TRIGGER search_user_delete AFTER DELETE ON users BEGIN
    DELETE FROM entity_index WHERE rowid = -OLD.id;
END;

CREATE TRIGGER search_user_namespace AFTER UPDATE OF username ON users
WHEN NEW.username COLLATE BINARY <> OLD.username COLLATE BINARY BEGIN
    DELETE FROM entity_index WHERE rowid IN (SELECT id FROM repos WHERE owner_id = NEW.id AND org_id IS NULL);
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT id, kind, id, name, description FROM searchable_entities
    WHERE kind = 'repo' AND id IN (SELECT id FROM repos WHERE owner_id = NEW.id AND org_id IS NULL);
END;
CREATE TRIGGER search_org_namespace AFTER UPDATE OF name ON orgs
WHEN NEW.name COLLATE BINARY <> OLD.name COLLATE BINARY BEGIN
    DELETE FROM entity_index WHERE rowid IN (SELECT id FROM repos WHERE org_id = NEW.id);
    INSERT INTO entity_index(rowid, kind, id, name, description)
    SELECT id, kind, id, name, description FROM searchable_entities
    WHERE kind = 'repo' AND id IN (SELECT id FROM repos WHERE org_id = NEW.id);
END;
