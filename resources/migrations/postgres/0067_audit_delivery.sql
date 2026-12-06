CREATE TABLE audit_delivery_control (
    id BIGINT PRIMARY KEY CHECK (id = 1),
    engine TEXT NOT NULL CHECK (engine IN ('go', 'rust'))
);
INSERT INTO audit_delivery_control (id, engine) VALUES (1, 'go');
ALTER TABLE audit_sinks ADD COLUMN delivery_generation BIGINT NOT NULL DEFAULT 0;

CREATE TABLE audit_sink_deliveries (
    id BIGSERIAL PRIMARY KEY,
    sink_id BIGINT NOT NULL REFERENCES audit_sinks(id) ON DELETE CASCADE,
    event_id BIGINT NOT NULL REFERENCES audit_events(id) ON DELETE CASCADE,
    generation BIGINT NOT NULL,
    attempts BIGINT NOT NULL DEFAULT 0,
    available_at_ms BIGINT NOT NULL DEFAULT 0,
    lease_until_ms BIGINT NOT NULL DEFAULT 0,
    lease_token TEXT NOT NULL DEFAULT '',
    UNIQUE (sink_id, event_id)
);
CREATE INDEX audit_sink_deliveries_event_idx ON audit_sink_deliveries(event_id);
CREATE INDEX audit_sink_deliveries_available_idx ON audit_sink_deliveries(available_at_ms, id);

CREATE FUNCTION queue_audit_sink_delivery() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.action <> '' AND (SELECT engine FROM audit_delivery_control WHERE id = 1) = 'rust' THEN
        INSERT INTO audit_sink_deliveries (sink_id, event_id, generation)
        SELECT id, NEW.id, delivery_generation FROM audit_sinks WHERE enabled <> 0 ORDER BY id FOR KEY SHARE;
    END IF;
    RETURN NEW;
END;
$$;
CREATE TRIGGER audit_sink_enqueue AFTER INSERT ON audit_events
FOR EACH ROW EXECUTE FUNCTION queue_audit_sink_delivery();

CREATE FUNCTION reset_audit_sink_deliveries() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    NEW.delivery_generation := OLD.delivery_generation + 1;
    DELETE FROM audit_sink_deliveries WHERE sink_id = NEW.id;
    RETURN NEW;
END;
$$;
CREATE TRIGGER audit_sink_clear_pending BEFORE UPDATE OF kind, target, enabled, secret, filter ON audit_sinks
FOR EACH ROW WHEN (OLD.kind <> NEW.kind OR OLD.target <> NEW.target OR OLD.enabled <> NEW.enabled
    OR OLD.secret <> NEW.secret OR OLD.filter <> NEW.filter)
EXECUTE FUNCTION reset_audit_sink_deliveries();
