ALTER TABLE deployments ADD COLUMN gitops_revision TEXT NOT NULL DEFAULT '';
ALTER TABLE deployments ADD COLUMN argo_application TEXT NOT NULL DEFAULT '';
ALTER TABLE deployments ADD COLUMN argo_namespace TEXT NOT NULL DEFAULT '';
ALTER TABLE deployments ADD COLUMN argo_project TEXT NOT NULL DEFAULT '';

CREATE TABLE deployment_deliveries (
    deployment_id   INTEGER PRIMARY KEY REFERENCES deployments(id) ON DELETE CASCADE,
    sync_state      TEXT NOT NULL DEFAULT '' CHECK (sync_state IN ('', 'dispatching', 'submitted', 'unknown')),
    requested_at    TEXT NOT NULL DEFAULT '',
    observed_at     TEXT NOT NULL DEFAULT '',
    sync_status     TEXT NOT NULL DEFAULT '',
    health_status   TEXT NOT NULL DEFAULT '',
    revision        TEXT NOT NULL DEFAULT '',
    operation_phase TEXT NOT NULL DEFAULT ''
);
