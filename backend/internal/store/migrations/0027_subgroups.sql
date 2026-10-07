-- Migration 0027: Subgroups (nested groups).
--
-- GitLab's signature org-structure feature: `novel-isr` contains `novel-isr/
-- front`, which contains `novel-isr/front/ui`. Each subgroup has its own
-- members, permissions, and repos; member role at the parent flows down by
-- default. Repos referenced as "owner/name" still live under their
-- immediate parent (no path nesting in repo URLs yet — that's a separate
-- routing change, intentionally deferred).
--
-- Schema strategy:
--   parent_id — nullable self-reference; NULL means top-level
--   path      — denormalized "novel-isr/front/ui" for O(1) name lookup. On
--               rename / move we walk the subtree and rewrite. Acceptable
--               cost: orgs change shape much less often than repos.

ALTER TABLE orgs ADD COLUMN parent_id INTEGER REFERENCES orgs(id) ON DELETE CASCADE;
ALTER TABLE orgs ADD COLUMN path TEXT NOT NULL DEFAULT '';
-- We can't ALTER an existing UNIQUE constraint, so we add a fresh unique index
-- on `path` (which is guaranteed to be set after the backfill below).
CREATE UNIQUE INDEX IF NOT EXISTS idx_orgs_path ON orgs(path);
CREATE INDEX IF NOT EXISTS idx_orgs_parent ON orgs(parent_id);

-- Backfill: every existing org becomes a top-level group whose path is its
-- own name (kept identical to the existing `name UNIQUE` constraint).
UPDATE orgs SET path = name WHERE path = '';
