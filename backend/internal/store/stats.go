package store

import "context"

// WebhookDeliveryStats reports how many webhooks are configured and how many
// of them last delivered with an error (status >= 400) — used by the admin
// "system → queues" panel to spot misconfigured destinations.
func (s *Store) WebhookDeliveryStats(ctx context.Context) (configured int, recentFailed int, err error) {
	if err := s.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM webhooks WHERE active = 1`).Scan(&configured); err != nil {
		return 0, 0, err
	}
	if err := s.db.QueryRowContext(ctx,
		`SELECT COUNT(*) FROM webhooks WHERE active = 1 AND last_status >= 400`).Scan(&recentFailed); err != nil {
		return 0, 0, err
	}
	return configured, recentFailed, nil
}

// ActiveImportCount returns the number of imports currently pending or running.
func (s *Store) ActiveImportCount(ctx context.Context) (int, error) {
	var n int
	err := s.db.QueryRowContext(ctx,
		`SELECT COUNT(*) FROM imports WHERE status IN ('pending','running')`).Scan(&n)
	return n, err
}
