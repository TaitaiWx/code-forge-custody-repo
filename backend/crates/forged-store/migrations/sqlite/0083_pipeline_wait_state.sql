UPDATE pipelines
SET status = CASE
    WHEN EXISTS (SELECT 1 FROM jobs WHERE pipeline_id = pipelines.id AND status = 'running')
        THEN 'running'
    ELSE 'pending'
END
WHERE status = 'awaiting_approval' AND EXISTS (
    SELECT 1 FROM jobs WHERE pipeline_id = pipelines.id
      AND status IN ('running', 'queued-external', 'queued-local', 'queued-shell')
);
