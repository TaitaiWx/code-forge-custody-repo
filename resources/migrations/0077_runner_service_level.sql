ALTER TABLE jobs ADD COLUMN runner_service_level INTEGER NOT NULL DEFAULT 0
    CHECK (runner_service_level BETWEEN 0 AND 3);
