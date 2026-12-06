CREATE OR REPLACE FUNCTION queue_audit_sink_delivery() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    IF NEW.action <> '' AND (SELECT engine FROM audit_delivery_control WHERE id = 1) = 'rust' THEN
        INSERT INTO audit_sink_deliveries (sink_id, event_id, generation)
        SELECT sink.id, NEW.id, sink.delivery_generation
        FROM audit_sinks AS sink
        WHERE sink.enabled <> 0
        ORDER BY sink.id
        FOR KEY SHARE OF sink;
    END IF;
    RETURN NEW;
END;
$$;
