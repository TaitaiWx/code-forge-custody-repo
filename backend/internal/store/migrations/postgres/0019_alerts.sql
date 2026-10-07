-- Round 30: proactive system alerts
--
-- Until now, monitoring was pull-only — admin had to watch /metrics or the
-- system console. This adds threshold-based alerts that fire a webhook (Slack
-- / generic JSON) when a metric crosses a configured limit, and again when it
-- recovers. State is persisted so transitions don't double-fire across
-- restarts and multiple replicas read consistent state.

CREATE TABLE IF NOT EXISTS alerts (
    id              BIGSERIAL PRIMARY KEY,
    name            TEXT    NOT NULL UNIQUE,            -- "prod-queue-jam", "main-disk-full"
    metric          TEXT    NOT NULL,                   -- 'ci_queue_depth' | 'disk_pct' | 'webhook_pending' | 'failed_pushes_5m'
    op              TEXT    NOT NULL DEFAULT '>',       -- '>' or '<'
    threshold       DOUBLE PRECISION    NOT NULL,
    -- Webhook URL receives a POST with JSON: {alert, metric, value, threshold, state, fired_at}
    webhook_url     TEXT    NOT NULL,
    -- Optional Slack-style transformer ("slack", "raw"); raw posts the JSON above.
    transformer     TEXT    NOT NULL DEFAULT 'raw',
    -- Last evaluated state — 'ok' or 'firing'. Used to avoid double-firing.
    state           TEXT    NOT NULL DEFAULT 'ok',
    last_value      DOUBLE PRECISION    NOT NULL DEFAULT 0,
    last_fired_at   TEXT    NOT NULL DEFAULT '',
    last_recovered_at TEXT  NOT NULL DEFAULT '',
    enabled         BIGINT NOT NULL DEFAULT 1,
    created_at      TEXT    NOT NULL,
    updated_at      TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_alerts_enabled ON alerts(enabled);
