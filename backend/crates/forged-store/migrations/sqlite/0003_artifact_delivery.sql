ALTER TABLE ci_artifacts ADD COLUMN sha256 TEXT NOT NULL DEFAULT '';
ALTER TABLE ci_artifacts ADD COLUMN verified_at TEXT NOT NULL DEFAULT '';
ALTER TABLE ci_artifacts ADD COLUMN verified_signature_id BIGINT REFERENCES ci_artifacts(id) ON DELETE SET NULL;
CREATE INDEX idx_artifact_pair ON ci_artifacts(job_id, name, id);
CREATE INDEX idx_artifact_proof ON ci_artifacts(verified_signature_id);
CREATE TABLE release_artifacts (
    release_id BIGINT NOT NULL REFERENCES releases(id) ON DELETE CASCADE,
    artifact_id BIGINT NOT NULL REFERENCES ci_artifacts(id),
    signature_id BIGINT NOT NULL REFERENCES ci_artifacts(id),
    PRIMARY KEY(release_id, artifact_id)
);
CREATE INDEX idx_release_artifact ON release_artifacts(artifact_id);
CREATE INDEX idx_release_signature ON release_artifacts(signature_id);
ALTER TABLE deployments ADD COLUMN artifact_id BIGINT REFERENCES ci_artifacts(id);
ALTER TABLE deployments ADD COLUMN signature_id BIGINT REFERENCES ci_artifacts(id);
ALTER TABLE deployments ADD COLUMN artifact_sha256 TEXT;
ALTER TABLE deployments ADD COLUMN rollback_of BIGINT;
CREATE INDEX idx_deployment_artifact ON deployments(artifact_id);
CREATE INDEX idx_deployment_signature ON deployments(signature_id);
CREATE TABLE release_rules (
    repo_id BIGINT PRIMARY KEY REFERENCES repos(id) ON DELETE CASCADE,
    names TEXT NOT NULL,
    enabled_at TEXT NOT NULL
);
CREATE TABLE release_requests (
    repo_id BIGINT NOT NULL REFERENCES release_rules(repo_id) ON DELETE CASCADE,
    tag TEXT NOT NULL,
    commit_sha TEXT NOT NULL,
    actor_id BIGINT NOT NULL REFERENCES users(id),
    next_attempt BIGINT NOT NULL,
    expires BIGINT NOT NULL,
    PRIMARY KEY(repo_id, tag)
);
CREATE INDEX idx_release_requests_due ON release_requests(next_attempt);
