ALTER TABLE webhook_deliveries ADD COLUMN lease_token TEXT NOT NULL DEFAULT '';
ALTER TABLE webhook_deliveries ADD COLUMN lease_until_ms BIGINT NOT NULL DEFAULT 0;
