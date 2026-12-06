-- SQLite serializes writers. Check the other namespace table inside each write
-- so that signup, SSO, CLI account creation and organization creation agree.
CREATE TRIGGER reserve_user_namespace_on_insert BEFORE INSERT ON users
WHEN EXISTS (SELECT 1 FROM orgs WHERE name = NEW.username)
BEGIN
    SELECT RAISE(ABORT, 'namespace already in use');
END;

CREATE TRIGGER reserve_user_namespace_on_rename BEFORE UPDATE OF username ON users
WHEN NEW.username <> OLD.username COLLATE NOCASE
    AND EXISTS (SELECT 1 FROM orgs WHERE name = NEW.username)
BEGIN
    SELECT RAISE(ABORT, 'namespace already in use');
END;

CREATE TRIGGER reserve_org_namespace_on_insert BEFORE INSERT ON orgs
WHEN EXISTS (SELECT 1 FROM users WHERE username = NEW.name)
BEGIN
    SELECT RAISE(ABORT, 'namespace already in use');
END;

CREATE TRIGGER reserve_org_namespace_on_rename BEFORE UPDATE OF name ON orgs
WHEN NEW.name <> OLD.name COLLATE NOCASE
    AND EXISTS (SELECT 1 FROM users WHERE username = NEW.name)
BEGIN
    SELECT RAISE(ABORT, 'namespace already in use');
END;
