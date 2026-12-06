package store

import (
	"context"
	"database/sql"
	"errors"
	"time"
)

const WebhookDeliveryLease = 30 * time.Second

type WebhookDelivery struct {
	ID         int64
	WebhookID  int64
	RepoID     int64
	Event      string
	Payload    string
	Status     string
	Attempts   int
	AttemptMax int
	NextRunAt  time.Time
	LastStatus int
	LastError  string
	CreatedAt  time.Time
	FinishedAt *time.Time
	LeaseToken string `json:"-"`
}

const webhookDeliveryColumns = `id, webhook_id, repo_id, event, payload, status, attempts, attempt_max, next_run_at,
	last_status, last_error, created_at, finished_at, lease_token`

// EnqueueWebhookDelivery persists the raw body before any network delivery.
func (s *Store) EnqueueWebhookDelivery(ctx context.Context, webhookID, repoID int64, event, payload string) (int64, error) {
	now := nowUTC()
	id, err := insertID(ctx, s.db, `INSERT INTO webhook_deliveries
		(webhook_id, repo_id, event, payload, status, attempts, attempt_max, next_run_at, created_at, push_event_key)
		VALUES (?, ?, ?, ?, 'pending', 0, 5, ?, ?, ?) ON CONFLICT(webhook_id, push_event_key) DO NOTHING`,
		webhookID, repoID, event, payload, now, now, pushEventKey(ctx, event))
	if errors.Is(err, sql.ErrNoRows) {
		return 0, nil
	}
	return id, err
}

// ClaimWebhookDeliveries reserves due rows in the same statement that reads
// them. Another dispatcher may reclaim a row after its lease expires.
func (s *Store) ClaimWebhookDeliveries(ctx context.Context, now time.Time, limit int) ([]*WebhookDelivery, error) {
	if limit <= 0 {
		return nil, nil
	}
	token, err := randomToken(16)
	if err != nil {
		return nil, err
	}
	queue := `SELECT id FROM webhook_deliveries WHERE status = 'pending' AND next_run_at <= ? AND lease_until_ms <= ?
		ORDER BY next_run_at, id LIMIT ?`
	if s.isPostgres() {
		queue += ` FOR UPDATE SKIP LOCKED`
	}
	rows, err := s.db.QueryContext(ctx, `UPDATE webhook_deliveries SET lease_token = ?, lease_until_ms = ?
		WHERE id IN (`+queue+`) RETURNING `+webhookDeliveryColumns,
		token, now.Add(WebhookDeliveryLease).UnixMilli(), fixedUTC(now), now.UnixMilli(), limit)
	if err != nil {
		return nil, err
	}
	return collectWebhookDeliveries(rows)
}

// CompleteWebhookDelivery records the result only for the current claim.
// A nonzero retryAt releases the lease and schedules another attempt.
func (s *Store) CompleteWebhookDelivery(ctx context.Context, delivery *WebhookDelivery, status int, message string, retryAt time.Time) error {
	state := "success"
	var finishedAt, nextRunAt any = nowUTC(), nil
	if !retryAt.IsZero() {
		state = "pending"
		finishedAt, nextRunAt = nil, fixedUTC(retryAt)
	} else if message != "" {
		state = "failed"
	}
	res, err := s.db.ExecContext(ctx, `UPDATE webhook_deliveries SET status = ?, last_status = ?, last_error = ?,
		attempts = attempts + 1, finished_at = ?, next_run_at = COALESCE(?, next_run_at), lease_token = '', lease_until_ms = 0
		WHERE id = ? AND status = 'pending' AND lease_token = ? AND lease_token <> ''`,
		state, status, truncErr(message), finishedAt, nextRunAt, delivery.ID, delivery.LeaseToken)
	if err != nil {
		return err
	}
	n, err := res.RowsAffected()
	if err == nil && n == 0 {
		return ErrNotFound
	}
	return err
}

func (s *Store) ListDeliveriesForWebhook(ctx context.Context, repoID, webhookID int64, limit int) ([]*WebhookDelivery, error) {
	rows, err := s.db.QueryContext(ctx, `SELECT `+webhookDeliveryColumns+` FROM webhook_deliveries
		WHERE repo_id = ? AND webhook_id = ? ORDER BY created_at DESC LIMIT ?`, repoID, webhookID, limit)
	if err != nil {
		return nil, err
	}
	return collectWebhookDeliveries(rows)
}

func collectWebhookDeliveries(rows *sql.Rows) ([]*WebhookDelivery, error) {
	defer rows.Close()
	out := []*WebhookDelivery{}
	for rows.Next() {
		d := &WebhookDelivery{}
		var nextRun, created string
		var finished sql.NullString
		if err := rows.Scan(&d.ID, &d.WebhookID, &d.RepoID, &d.Event, &d.Payload, &d.Status, &d.Attempts,
			&d.AttemptMax, &nextRun, &d.LastStatus, &d.LastError, &created, &finished, &d.LeaseToken); err != nil {
			return nil, err
		}
		d.NextRunAt, d.CreatedAt = parseTime(nextRun), parseTime(created)
		if finished.Valid {
			at := parseTime(finished.String)
			d.FinishedAt = &at
		}
		out = append(out, d)
	}
	return out, rows.Err()
}

func (s *Store) LookupWebhook(ctx context.Context, id int64) (*Webhook, error) {
	row := s.db.QueryRowContext(ctx, `SELECT id, repo_id, url, secret, events, active, created_at, last_status,
		last_at, COALESCE(transformer, 'raw') FROM webhooks WHERE id = ?`, id)
	return scanWebhook(row)
}

func (s *Store) PruneOldDeliveries(ctx context.Context, olderThan time.Duration) (int64, error) {
	res, err := s.db.ExecContext(ctx, `DELETE FROM webhook_deliveries WHERE status != 'pending'
		AND COALESCE(finished_at, created_at) < ?`, fixedUTC(time.Now().Add(-olderThan)))
	if err != nil {
		return 0, err
	}
	return res.RowsAffected()
}
