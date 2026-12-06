ALTER TABLE users ADD COLUMN retired_at TEXT NOT NULL DEFAULT '';

-- Older versions sent organization repositories to the creator's trash.
-- A matching timestamp identifies that specific account-removal cascade.
UPDATE repos SET deleted_at = ''
WHERE org_id IS NOT NULL AND deleted_at <> ''
  AND EXISTS (SELECT 1 FROM users u WHERE u.id = repos.owner_id AND u.deleted_at = repos.deleted_at);
