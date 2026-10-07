package store

import (
	"context"
	"database/sql"
	"errors"
	"time"
)

type Webhook struct {
	ID          int64
	RepoID      int64
	URL         string
	Secret      string
	Events      string
	Active      bool
	CreatedAt   time.Time
	LastStatus  int
	LastAt      *time.Time
	Transformer string // "raw" | "slack" | "dingtalk" | "feishu"
}

func (s *Store) CreateWebhook(ctx context.Context, repoID int64, url, secret, events, transformer string) (int64, error) {
	if events == "" {
		events = "push,pr,issue,pipeline"
	}
	if transformer == "" {
		transformer = "raw"
	}
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO webhooks (repo_id, url, secret, events, active, created_at, transformer) VALUES (?, ?, ?, ?, 1, ?, ?)`,
		repoID, url, secret, events, nowUTC(), transformer)
	if err != nil {
		return 0, err
	}
	return res.LastInsertId()
}

func (s *Store) ListWebhooks(ctx context.Context, repoID int64) ([]*Webhook, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, repo_id, url, secret, events, active, created_at, last_status, last_at, COALESCE(transformer, 'raw')
		 FROM webhooks WHERE repo_id = ? ORDER BY id`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*Webhook
	for rows.Next() {
		w, err := scanWebhook(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, w)
	}
	return out, rows.Err()
}

func (s *Store) DeleteWebhook(ctx context.Context, repoID, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM webhooks WHERE id = ? AND repo_id = ?`, id, repoID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) RecordWebhookDelivery(ctx context.Context, id int64, status int) {
	_, _ = s.db.ExecContext(ctx,
		`UPDATE webhooks SET last_status = ?, last_at = ? WHERE id = ?`, status, nowUTC(), id)
}

func scanWebhook(rs rowScanner) (*Webhook, error) {
	var w Webhook
	var active int
	var created string
	var lastAt sql.NullString
	var transformer sql.NullString
	if err := rs.Scan(&w.ID, &w.RepoID, &w.URL, &w.Secret, &w.Events, &active, &created, &w.LastStatus, &lastAt, &transformer); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	w.Active = active != 0
	w.CreatedAt = parseTime(created)
	if lastAt.Valid {
		t := parseTime(lastAt.String)
		w.LastAt = &t
	}
	w.Transformer = "raw"
	if transformer.Valid && transformer.String != "" {
		w.Transformer = transformer.String
	}
	return &w, nil
}
