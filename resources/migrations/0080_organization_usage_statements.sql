CREATE TABLE organization_usage_statements (
    org_id INTEGER NOT NULL,
    month TEXT NOT NULL,
    statement TEXT NOT NULL,
    PRIMARY KEY (org_id, month)
);
