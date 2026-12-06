-- A repository's workspace comes from its current namespace. A root
-- organization owns every descendant; personal repositories have their
-- own workspace keyed by immutable user ID.
CREATE VIEW namespace_workspaces AS
WITH RECURSIVE org_roots(org_id, root_id) AS (
    SELECT id, id FROM orgs WHERE parent_id IS NULL
    UNION ALL
    SELECT child.id, org_roots.root_id
    FROM orgs child JOIN org_roots ON child.parent_id = org_roots.org_id
)
SELECT 'personal:' || CAST(id AS TEXT) AS workspace_id, 'personal' AS kind, id AS owner_id, id AS namespace_id
FROM users
UNION ALL
SELECT 'org:' || CAST(root_id AS TEXT), 'organization', root_id, org_id FROM org_roots;

CREATE VIEW repository_workspaces AS
SELECT r.id AS repo_id, 'personal:' || CAST(r.owner_id AS TEXT) AS workspace_id,
       'personal' AS kind, r.owner_id
FROM repos r WHERE r.org_id IS NULL
UNION ALL
SELECT r.id, n.workspace_id, n.kind, n.owner_id
FROM repos r JOIN namespace_workspaces n ON n.kind = 'organization' AND n.namespace_id = r.org_id;

CREATE TABLE ci_workspace_dispatch (
    workspace_id TEXT PRIMARY KEY,
    pipeline_limit INTEGER NOT NULL DEFAULT 4 CHECK (pipeline_limit BETWEEN 1 AND 1024),
    runner_job_limit INTEGER NOT NULL DEFAULT 16 CHECK (runner_job_limit BETWEEN 1 AND 4096),
    last_pipeline_dispatch BIGINT NOT NULL DEFAULT 0,
    last_runner_dispatch BIGINT NOT NULL DEFAULT 0
);

INSERT INTO ci_workspace_dispatch (workspace_id)
SELECT DISTINCT workspace_id FROM repository_workspaces;

CREATE INDEX idx_ci_workspace_dispatch_order ON ci_workspace_dispatch(last_pipeline_dispatch, workspace_id);
CREATE INDEX idx_pipeline_active_leases_by_repo ON pipelines(repo_id, dispatch_until)
WHERE dispatch_until > 0 AND status IN ('pending', 'running', 'awaiting_approval');
CREATE INDEX idx_pipeline_dispatch_by_repo ON pipelines(repo_id, dispatch_ready, id)
WHERE status IN ('pending', 'running', 'awaiting_approval');
CREATE INDEX idx_workspace_runner_leases ON jobs(pipeline_id)
WHERE status = 'running' AND runner_id IS NOT NULL;
