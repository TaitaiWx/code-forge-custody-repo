package store

import (
	"context"
	"database/sql"
	"errors"
	"time"
)

// scheduled_runs tracks when a cron-triggered workflow last fired for a given
// (repo, schedule expression) pair. The CI scheduler reads/writes it to
// avoid double-triggering within the same minute.
//
// Previously the CI engine reached straight into store.DB() to run two ad-hoc
// SQL queries. That coupled `internal/ci` to the concrete `*store.Store`
// type — a barrier to writing CI engine UT without spinning up SQLite. These
// two named methods replace those raw queries; the ci package now talks to
// `PipelineStore` (an interface) instead of `*store.Store`.

// ErrNoScheduledRun is returned by GetScheduledRunLastAt when no row exists
// for the (repo, schedule) pair. It is NOT a system failure — the caller
// treats it as "never fired before, please fire now."
var ErrNoScheduledRun = errors.New("no scheduled_runs row for repo+schedule")

// GetScheduledRunLastAt returns when the scheduled workflow last fired for
// the given (repo, expr) pair. Returns ErrNoScheduledRun if no row exists.
func (s *Store) GetScheduledRunLastAt(ctx context.Context, repoID int64, schedule string) (time.Time, error) {
	var lastAt string
	row := s.db.QueryRowContext(ctx,
		`SELECT last_at FROM scheduled_runs WHERE repo_id = ? AND schedule = ?`, repoID, schedule)
	if err := row.Scan(&lastAt); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return time.Time{}, ErrNoScheduledRun
		}
		return time.Time{}, err
	}
	t, err := time.Parse(time.RFC3339Nano, lastAt)
	if err != nil {
		return time.Time{}, err
	}
	return t, nil
}

// UpsertScheduledRunLastAt records `t` as the last-fired time for the
// (repo, schedule) pair, creating the row if needed.
//
// The SQL is emitted through Store.Dialect().UpsertSQL so this works
// against both SQLite (`?` placeholders) and Postgres (`$N`). See the
// package doc in store.go for how the two engines share one copy of the SQL.
func (s *Store) UpsertScheduledRunLastAt(ctx context.Context, repoID int64, schedule string, t time.Time) error {
	q := s.Dialect().UpsertSQL("scheduled_runs",
		[]string{"repo_id", "schedule", "last_at"},
		[]string{"repo_id", "schedule"},
		[]string{"last_at"})
	_, err := s.db.ExecContext(ctx, q, repoID, schedule, t.Format(time.RFC3339Nano))
	return err
}
