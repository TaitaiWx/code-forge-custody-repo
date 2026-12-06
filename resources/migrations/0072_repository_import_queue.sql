CREATE TABLE repository_import_batches (
    id          TEXT PRIMARY KEY,
    lease_until INTEGER NOT NULL
);
CREATE INDEX idx_import_batches_lease ON repository_import_batches(lease_until);

ALTER TABLE imports ADD COLUMN batch_id TEXT REFERENCES repository_import_batches(id) ON DELETE SET NULL;
ALTER TABLE imports ADD COLUMN destination_scope TEXT NOT NULL DEFAULT '';
ALTER TABLE imports ADD COLUMN destination_name TEXT NOT NULL DEFAULT '';

CREATE INDEX idx_imports_batch ON imports(batch_id);
CREATE UNIQUE INDEX idx_imports_active_destination ON imports(destination_scope, destination_name)
    WHERE destination_scope <> '' AND status IN ('pending', 'running');
