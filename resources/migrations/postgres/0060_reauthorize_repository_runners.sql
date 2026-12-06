UPDATE runners
SET disabled_reason = 'repository runner must be registered again by an administrator'
WHERE repo_id IS NOT NULL AND COALESCE(disabled_reason, '') = '';
