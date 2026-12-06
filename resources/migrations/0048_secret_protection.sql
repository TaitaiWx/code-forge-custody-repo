CREATE TABLE repo_secret_protection (
    repo_id INTEGER PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    mode TEXT NOT NULL CHECK (mode IN ('monitor', 'block'))
);
