ALTER TABLE issues ADD COLUMN github_key TEXT;
ALTER TABLE issues ADD COLUMN github_author TEXT;
CREATE UNIQUE INDEX idx_issues_github ON issues (repo_id, github_key) WHERE github_key IS NOT NULL;

ALTER TABLE pull_requests ADD COLUMN github_key TEXT;
ALTER TABLE pull_requests ADD COLUMN github_author TEXT;
ALTER TABLE pull_requests ADD COLUMN github_base_sha TEXT;
ALTER TABLE pull_requests ADD COLUMN github_head_sha TEXT;
CREATE UNIQUE INDEX idx_pull_requests_github ON pull_requests (repo_id, github_key) WHERE github_key IS NOT NULL;

ALTER TABLE issue_comments ADD COLUMN github_key TEXT;
ALTER TABLE issue_comments ADD COLUMN github_author TEXT;
CREATE UNIQUE INDEX idx_issue_comments_github ON issue_comments (issue_id, github_key) WHERE github_key IS NOT NULL;

ALTER TABLE pr_comments ADD COLUMN github_key TEXT;
ALTER TABLE pr_comments ADD COLUMN github_author TEXT;
CREATE UNIQUE INDEX idx_pr_comments_github ON pr_comments (pr_id, github_key) WHERE github_key IS NOT NULL;

ALTER TABLE releases ADD COLUMN github_key TEXT;
ALTER TABLE releases ADD COLUMN github_author TEXT;
CREATE UNIQUE INDEX idx_releases_github ON releases (repo_id, github_key) WHERE github_key IS NOT NULL;
