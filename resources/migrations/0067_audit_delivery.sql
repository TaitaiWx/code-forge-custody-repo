CREATE TABLE audit_delivery_control (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    engine TEXT NOT NULL CHECK (engine IN ('go', 'rust'))
);
INSERT INTO audit_delivery_control (id, engine) VALUES (1, 'go');
ALTER TABLE audit_sinks ADD COLUMN delivery_generation INTEGER NOT NULL DEFAULT 0;

CREATE TABLE audit_sink_deliveries (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    sink_id INTEGER NOT NULL REFERENCES audit_sinks(id) ON DELETE CASCADE,
    event_id INTEGER NOT NULL REFERENCES audit_events(id) ON DELETE CASCADE,
    generation INTEGER NOT NULL,
    attempts INTEGER NOT NULL DEFAULT 0,
    available_at_ms INTEGER NOT NULL DEFAULT 0,
    lease_until_ms INTEGER NOT NULL DEFAULT 0,
    lease_token TEXT NOT NULL DEFAULT '',
    UNIQUE (sink_id, event_id)
);
CREATE INDEX audit_sink_deliveries_event_idx ON audit_sink_deliveries(event_id);
CREATE INDEX audit_sink_deliveries_available_idx ON audit_sink_deliveries(available_at_ms, id);

CREATE TRIGGER audit_sink_enqueue AFTER INSERT ON audit_events
WHEN NEW.action <> '' AND (SELECT engine FROM audit_delivery_control WHERE id = 1) = 'rust'
BEGIN
    INSERT INTO audit_sink_deliveries (sink_id, event_id, generation)
    SELECT id, NEW.id, delivery_generation FROM audit_sinks WHERE enabled <> 0 ORDER BY id;
END;

CREATE TRIGGER audit_sink_clear_pending AFTER UPDATE OF kind, target, enabled, secret, filter ON audit_sinks
WHEN OLD.kind <> NEW.kind OR OLD.target <> NEW.target OR OLD.enabled <> NEW.enabled
    OR OLD.secret <> NEW.secret OR OLD.filter <> NEW.filter
BEGIN
    UPDATE audit_sinks SET delivery_generation = OLD.delivery_generation + 1 WHERE id = NEW.id;
    DELETE FROM audit_sink_deliveries WHERE sink_id = NEW.id;
END;
