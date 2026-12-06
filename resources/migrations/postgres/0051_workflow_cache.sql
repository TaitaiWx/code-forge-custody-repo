ALTER TABLE ci_cache ADD COLUMN ref_scope TEXT NOT NULL DEFAULT '';
CREATE INDEX idx_ci_cache_ref_scope ON ci_cache(repo_id, ref_scope, version_hash, cache_key);
