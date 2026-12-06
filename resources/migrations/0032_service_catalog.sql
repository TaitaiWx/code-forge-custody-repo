CREATE TABLE service_catalog_repositories (
    repo_id INTEGER PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE
);
