ALTER TABLE runners ADD COLUMN local_docker INTEGER NOT NULL DEFAULT 0 CHECK (local_docker IN (0, 1));

CREATE UNIQUE INDEX idx_local_docker_runner_token ON runners(token_hash) WHERE local_docker = 1;
