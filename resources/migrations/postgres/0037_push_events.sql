ALTER TABLE pipelines ADD COLUMN push_event_key TEXT;
CREATE UNIQUE INDEX idx_pipeline_push_event ON pipelines(push_event_key);

ALTER TABLE webhook_deliveries ADD COLUMN push_event_key TEXT;
CREATE UNIQUE INDEX idx_webhook_push_event ON webhook_deliveries(webhook_id, push_event_key);

ALTER TABLE activity_log ADD COLUMN push_event_key TEXT;
CREATE UNIQUE INDEX idx_activity_push_event ON activity_log(push_event_key);
