-- A unique shared claim covers concurrent writes even when they use
-- repeatable read. Keep the count so legacy user/org collisions survive
-- upgrades and release the name after their last holder is removed.
LOCK TABLE orgs, users IN SHARE ROW EXCLUSIVE MODE;

CREATE TABLE account_namespace_claims (
    name citext PRIMARY KEY,
    holders bigint NOT NULL CHECK (holders >= 0)
);

CREATE FUNCTION rebuild_account_namespace_claims() RETURNS void LANGUAGE sql AS $$
    DELETE FROM account_namespace_claims;
    INSERT INTO account_namespace_claims(name, holders)
    SELECT name, COUNT(*) FROM (
        SELECT username AS name FROM users
        UNION ALL
        SELECT name FROM orgs
    ) accounts GROUP BY name;
$$;
SELECT rebuild_account_namespace_claims();

CREATE FUNCTION reserve_account_namespace() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    old_name citext;
    new_name citext;
    remaining bigint;
BEGIN
    IF TG_TABLE_NAME = 'users' THEN
        IF TG_OP <> 'INSERT' THEN old_name := OLD.username; END IF;
        IF TG_OP <> 'DELETE' THEN new_name := NEW.username; END IF;
    ELSE
        IF TG_OP <> 'INSERT' THEN old_name := OLD.name; END IF;
        IF TG_OP <> 'DELETE' THEN new_name := NEW.name; END IF;
    END IF;
    IF old_name IS NOT DISTINCT FROM new_name THEN RETURN NULL; END IF;
    IF new_name IS NOT NULL THEN
        INSERT INTO account_namespace_claims(name, holders) VALUES (new_name, 1);
    END IF;
    IF old_name IS NOT NULL THEN
        UPDATE account_namespace_claims SET holders = holders - 1
        WHERE name = old_name RETURNING holders INTO remaining;
        IF remaining = 0 THEN
            DELETE FROM account_namespace_claims WHERE name = old_name;
        END IF;
    END IF;
    RETURN NULL;
END;
$$;

-- AFTER triggers only reserve names for successful writes, including when a
-- caller uses INSERT ... ON CONFLICT DO NOTHING.
CREATE TRIGGER reserve_user_namespace AFTER INSERT OR UPDATE OF username OR DELETE ON users
FOR EACH ROW EXECUTE FUNCTION reserve_account_namespace();
CREATE TRIGGER reserve_org_namespace AFTER INSERT OR UPDATE OF name OR DELETE ON orgs
FOR EACH ROW EXECUTE FUNCTION reserve_account_namespace();
