CREATE TABLE group_merge_approvals (
    org_id INTEGER NOT NULL REFERENCES orgs(id) ON DELETE CASCADE,
    branch TEXT NOT NULL,
    required_approvals INTEGER NOT NULL CHECK (required_approvals BETWEEN 1 AND 100),
    PRIMARY KEY (org_id, branch)
);
