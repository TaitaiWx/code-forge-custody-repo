package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"strings"
	"time"
)

// Alert is one threshold rule wired to a webhook.
type Alert struct {
	ID                 int64     `json:"id"`
	Name               string    `json:"name"`
	Metric             string    `json:"metric"` // see ValidAlertMetrics
	Op                 string    `json:"op"`     // ">" | "<"
	Threshold          float64   `json:"threshold"`
	WebhookURL         string    `json:"webhook_url"`
	Transformer        string    `json:"transformer"` // "raw" | "slack"
	State              string    `json:"state"`       // "ok" | "firing"
	LastValue          float64   `json:"last_value"`
	LastFiredAt        time.Time `json:"last_fired_at,omitempty"`
	LastRecoveredAt    time.Time `json:"last_recovered_at,omitempty"`
	Enabled            bool      `json:"enabled"`
	CreatedAt          time.Time `json:"created_at"`
	UpdatedAt          time.Time `json:"updated_at"`
	evaluationRevision int64
}

// ValidAlertMetrics is the closed set of metrics the alerts engine knows how
// to evaluate. Adding a new one here also requires teaching the evaluator.
var ValidAlertMetrics = []string{
	"ci_queue_depth",   // current depth of the CI queue
	"disk_pct",         // % of dataDir filesystem in use
	"webhook_pending",  // webhook deliveries waiting to retry
	"failed_pushes_5m", // pushes rejected by pre-receive in the last 5 minutes
	"ci_active_jobs",   // currently-running CI jobs
}

func (s *Store) UpsertAlert(ctx context.Context, a Alert) (int64, error) {
	if a.Name == "" {
		return 0, fmt.Errorf("name required")
	}
	if !alertMetricValid(a.Metric) {
		return 0, fmt.Errorf("metric must be one of: %s", strings.Join(ValidAlertMetrics, ","))
	}
	if a.Op != ">" && a.Op != "<" {
		return 0, fmt.Errorf("op must be > or <")
	}
	if a.WebhookURL == "" {
		return 0, fmt.Errorf("webhook_url required")
	}
	if a.Transformer == "" {
		a.Transformer = "raw"
	}
	now := nowUTC()
	id, err := insertID(ctx, s.db, `
		INSERT INTO alerts (name, metric, op, threshold, webhook_url, transformer, state, enabled, created_at, updated_at)
		VALUES (?, ?, ?, ?, ?, ?, 'ok', ?, ?, ?)
		ON CONFLICT(name) DO UPDATE SET
		    metric = excluded.metric,
		    op = excluded.op,
		    threshold = excluded.threshold,
		    webhook_url = excluded.webhook_url,
		    transformer = excluded.transformer,
		    enabled = excluded.enabled,
		    updated_at = excluded.updated_at`,
		a.Name, a.Metric, a.Op, a.Threshold, a.WebhookURL, a.Transformer, boolToInt(a.Enabled), now, now)
	if err != nil {
		return 0, err
	}
	if id == 0 {
		row := s.readDB().QueryRowContext(ctx, `SELECT id FROM alerts WHERE name = ?`, a.Name)
		_ = row.Scan(&id)
	}
	return id, nil
}

func (s *Store) ListAlerts(ctx context.Context) ([]Alert, error) {
	rows, err := s.readDB().QueryContext(ctx, `
		SELECT id, name, metric, op, threshold, webhook_url, transformer, state, last_value,
		       last_fired_at, last_recovered_at, enabled, created_at, updated_at, evaluation_revision
		FROM alerts ORDER BY name`)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []Alert{}
	for rows.Next() {
		a, err := scanAlertRow(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, *a)
	}
	return out, rows.Err()
}

func (s *Store) GetAlert(ctx context.Context, id int64) (*Alert, error) {
	row := s.readDB().QueryRowContext(ctx, `
		SELECT id, name, metric, op, threshold, webhook_url, transformer, state, last_value,
		       last_fired_at, last_recovered_at, enabled, created_at, updated_at, evaluation_revision
		FROM alerts WHERE id = ?`, id)
	return scanAlertRow(row)
}

func scanAlertRow(row interface{ Scan(...any) error }) (*Alert, error) {
	var a Alert
	var fired, recovered, created, updated string
	var enabled int
	err := row.Scan(&a.ID, &a.Name, &a.Metric, &a.Op, &a.Threshold, &a.WebhookURL, &a.Transformer,
		&a.State, &a.LastValue, &fired, &recovered, &enabled, &created, &updated, &a.evaluationRevision)
	if errors.Is(err, sql.ErrNoRows) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, err
	}
	a.Enabled = enabled == 1
	if fired != "" {
		a.LastFiredAt, _ = time.Parse(time.RFC3339Nano, fired)
	}
	if recovered != "" {
		a.LastRecoveredAt, _ = time.Parse(time.RFC3339Nano, recovered)
	}
	a.CreatedAt, _ = time.Parse(time.RFC3339Nano, created)
	a.UpdatedAt, _ = time.Parse(time.RFC3339Nano, updated)
	return &a, nil
}

func (s *Store) DeleteAlert(ctx context.Context, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM alerts WHERE id = ?`, id)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// UpdateAlertEvaluation records a state transition (or a no-op tick).
// Called by the periodic evaluator.
func (s *Store) UpdateAlertEvaluation(ctx context.Context, id int64, value float64, newState string) error {
	_, err := s.updateAlertEvaluation(ctx, id, value, newState, nil)
	return err
}

// EvaluateAlert applies a sample only if the configured rule and prior sample
// are still current. Rust evaluators use the same revision.
func (s *Store) EvaluateAlert(ctx context.Context, alert Alert, value float64, newState string) (bool, error) {
	return s.updateAlertEvaluation(ctx, alert.ID, value, newState, &alert.evaluationRevision)
}

func (s *Store) LegacyAlertEvaluator(ctx context.Context) (bool, error) {
	var legacy bool
	err := s.db.QueryRowContext(ctx, "SELECT engine = 'go' FROM alert_evaluator WHERE id = 1").Scan(&legacy)
	return legacy, err
}

func (s *Store) updateAlertEvaluation(ctx context.Context, id int64, value float64, newState string, revision *int64) (bool, error) {
	if newState != "ok" && newState != "firing" {
		newState = ""
	}
	now := nowUTC()
	query := `UPDATE alerts SET last_value = ?, updated_at = ?,
		last_fired_at = CASE WHEN ? = 'firing' THEN ? ELSE last_fired_at END,
		last_recovered_at = CASE WHEN ? = 'ok' THEN ? ELSE last_recovered_at END,
		state = COALESCE(NULLIF(?, ''), state), evaluation_revision = evaluation_revision + 1
		WHERE id = ?`
	args := []any{value, now, newState, now, newState, now, newState, id}
	if revision != nil {
		query += " AND enabled <> 0 AND evaluation_revision = ? AND EXISTS (SELECT 1 FROM alert_evaluator WHERE id = 1 AND engine = 'go'"
		if s.isPostgres() {
			query += " FOR SHARE"
		}
		query += ")"
		args = append(args, *revision)
	}
	res, err := s.db.ExecContext(ctx, query, args...)
	if err != nil {
		return false, err
	}
	updated, err := res.RowsAffected()
	return updated > 0, err
}

// WebhookPendingCount returns how many webhook deliveries are queued for retry.
// Used by the alerts engine to drive a "deliveries piling up" alert.
func (s *Store) WebhookPendingCount(ctx context.Context) (int, error) {
	var n int
	err := s.readDB().QueryRowContext(ctx,
		`SELECT COUNT(1) FROM webhook_deliveries WHERE status = 'pending'`).Scan(&n)
	return n, err
}

// FailedPushes returns the number of audit events with action 'push.rejected'
// in the given window. Backed by audit_events; if the table is empty, returns 0.
func (s *Store) FailedPushes(ctx context.Context, window time.Duration) (int, error) {
	cutoff := time.Now().UTC().Add(-window).Format(time.RFC3339Nano)
	var n int
	err := s.readDB().QueryRowContext(ctx,
		`SELECT COUNT(1) FROM audit_events WHERE action = 'push.rejected' AND ts >= ?`,
		cutoff).Scan(&n)
	if err != nil && strings.Contains(err.Error(), "no such") {
		// Audit table may not exist on a fresh install; not a hard error.
		return 0, nil
	}
	return n, err
}

func alertMetricValid(m string) bool {
	for _, v := range ValidAlertMetrics {
		if v == m {
			return true
		}
	}
	return false
}
