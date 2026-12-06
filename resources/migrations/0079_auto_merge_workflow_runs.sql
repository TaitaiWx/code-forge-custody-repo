CREATE INDEX idx_pipelines_auto_merge_workflow_runs
    ON pipelines (repo_id, commit_sha, ref, trigger, workflow, created_at DESC, id DESC)
    WHERE trigger IN ('push', 'pull_request');
