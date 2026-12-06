CREATE TABLE service_catalog_repositories (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE
);
