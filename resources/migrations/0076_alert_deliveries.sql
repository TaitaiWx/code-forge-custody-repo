ALTER TABLE alerts ADD COLUMN evaluation_revision INTEGER NOT NULL DEFAULT 0;

CREATE TABLE alert_evaluator (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    engine TEXT NOT NULL DEFAULT 'go' CHECK (engine IN ('go', 'rust')),
    lease_token TEXT NOT NULL DEFAULT '',
    lease_until_ms INTEGER NOT NULL DEFAULT 0
);
INSERT INTO alert_evaluator (id) VALUES (1);

CREATE TABLE alert_deliveries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    alert_id INTEGER NOT NULL REFERENCES alerts(id) ON DELETE CASCADE,
    state TEXT NOT NULL CHECK (state IN ('ok', 'firing')),
    value REAL NOT NULL,
    fired_at TEXT NOT NULL,
    available_at_ms INTEGER NOT NULL,
    lease_until_ms INTEGER NOT NULL DEFAULT 0,
    lease_token TEXT NOT NULL DEFAULT '',
    attempts INTEGER NOT NULL DEFAULT 0
);

CREATE INDEX alert_deliveries_alert_idx ON alert_deliveries(alert_id, id);
CREATE INDEX alert_deliveries_due_idx ON alert_deliveries(available_at_ms, id);

CREATE TRIGGER alert_clear_pending AFTER UPDATE OF metric, op, threshold, webhook_url, transformer, enabled ON alerts
WHEN OLD.metric <> NEW.metric OR OLD.op <> NEW.op OR OLD.threshold <> NEW.threshold
    OR OLD.webhook_url <> NEW.webhook_url OR OLD.transformer <> NEW.transformer
    OR OLD.enabled <> NEW.enabled
BEGIN
    UPDATE alerts SET evaluation_revision = NEW.evaluation_revision + 1 WHERE id = NEW.id;
    DELETE FROM alert_deliveries WHERE alert_id = NEW.id;
END;
