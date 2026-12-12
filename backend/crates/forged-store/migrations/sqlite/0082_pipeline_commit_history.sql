CREATE INDEX idx_pipelines_commit_history ON pipelines(commit_sha, repo_id, id DESC);
