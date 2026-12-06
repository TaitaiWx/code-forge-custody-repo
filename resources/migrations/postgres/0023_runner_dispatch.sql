-- Migration 0023: external runner dispatch — the engine-side half of B2.
--
-- The runner protocol (registration / heartbeat / claim) shipped in
-- migration 0021, but `/claim` returned 204 ("nothing for you") because the
-- engine still ran every job in-process. This migration plus the engine
-- changes alongside it complete the dispatch story:
--
--   1. jobs.labels stores the `runs-on:` labels at create time so the claim
--      query can match a runner's label set against them without re-parsing
--      the workflow YAML.
--
--   2. jobs.status gains a new value 'queued-external' (it was already a free
--      TEXT column — no constraint change needed; documented here for
--      readers grepping for state values).
--
-- Status state machine after this migration:
--
--   pending         → queued in-process queue, will be picked up by a worker
--   running         → a worker (in-process or runner) is executing it
--   queued-external → waiting for a runner /claim; in-process workers skip it
--   awaiting_approval → deployment gate, parked
--   success | failure | canceled → terminal
--

ALTER TABLE jobs ADD COLUMN labels TEXT NOT NULL DEFAULT '';
CREATE INDEX IF NOT EXISTS idx_jobs_status_labels ON jobs(status, labels);
