ALTER TABLE issues ADD COLUMN assignee_id BIGINT REFERENCES users(id) ON DELETE SET NULL;
ALTER TABLE notifications ADD COLUMN mail_due_ms BIGINT;
ALTER TABLE notifications ADD COLUMN mail_attempts BIGINT NOT NULL DEFAULT 0;
ALTER TABLE notifications ADD COLUMN mail_status TEXT NOT NULL DEFAULT 'off';
ALTER TABLE notifications ADD COLUMN mail_actor_id BIGINT;
CREATE INDEX idx_notifications_delivery ON notifications(mail_due_ms, id) WHERE mail_due_ms IS NOT NULL;
ALTER TABLE notifications ADD COLUMN mail_digest_ms BIGINT;
CREATE INDEX idx_notifications_digest ON notifications(user_id, mail_digest_ms, id) WHERE mail_digest_ms IS NOT NULL;
