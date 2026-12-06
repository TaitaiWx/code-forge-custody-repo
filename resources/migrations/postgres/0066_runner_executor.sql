ALTER TABLE runners ADD COLUMN executor TEXT NOT NULL DEFAULT 'external'
    CHECK (executor IN ('external', 'docker', 'shell'));

UPDATE runners SET executor = 'docker' WHERE local_docker = 1;

DROP INDEX idx_local_docker_runner_token;
ALTER TABLE runners DROP COLUMN local_docker;

CREATE UNIQUE INDEX idx_managed_runner_token ON runners(token_hash) WHERE executor <> 'external';
