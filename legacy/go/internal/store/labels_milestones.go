package store

import (
	"context"
	"database/sql"
	"fmt"
	"time"
)

// --- Labels ---

type Label struct {
	ID          int64
	RepoID      int64
	Name        string
	Color       string
	Description string
	CreatedAt   time.Time
}

func (s *Store) CreateLabel(ctx context.Context, repoID int64, name, color, desc string) (int64, error) {
	if name == "" {
		return 0, fmt.Errorf("name required")
	}
	if color == "" {
		color = "#7aa2ff"
	}
	id, err := insertID(ctx, s.db,
		`INSERT INTO labels (repo_id, name, color, description, created_at)
		 VALUES (?, ?, ?, ?, ?)`,
		repoID, name, color, desc, nowUTC())
	if err != nil {
		return 0, err
	}
	return id, nil
}

func (s *Store) ListLabels(ctx context.Context, repoID int64) ([]*Label, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT id, repo_id, name, color, description, created_at FROM labels WHERE repo_id = ? ORDER BY name`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Label{}
	for rows.Next() {
		var l Label
		var created string
		if err := rows.Scan(&l.ID, &l.RepoID, &l.Name, &l.Color, &l.Description, &created); err != nil {
			return nil, err
		}
		l.CreatedAt = parseTime(created)
		out = append(out, &l)
	}
	return out, rows.Err()
}

func (s *Store) UpdateLabel(ctx context.Context, repoID, id int64, name, color, desc string) error {
	res, err := s.db.ExecContext(ctx,
		`UPDATE labels SET name = ?, color = ?, description = ? WHERE id = ? AND repo_id = ?`,
		name, color, desc, id, repoID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) DeleteLabel(ctx context.Context, repoID, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM labels WHERE id = ? AND repo_id = ?`, id, repoID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) SetIssueLabels(ctx context.Context, issueID int64, labelIDs []int64) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `DELETE FROM issue_labels WHERE issue_id = ?`, issueID); err != nil {
		return err
	}
	for _, lid := range labelIDs {
		if _, err := tx.ExecContext(ctx, `INSERT INTO issue_labels (issue_id, label_id) VALUES (?, ?) ON CONFLICT DO NOTHING`, issueID, lid); err != nil {
			return err
		}
	}
	return tx.Commit()
}

func (s *Store) SetPRLabels(ctx context.Context, prID int64, labelIDs []int64) error {
	tx, err := s.db.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	if _, err := tx.ExecContext(ctx, `DELETE FROM pr_labels WHERE pr_id = ?`, prID); err != nil {
		return err
	}
	for _, lid := range labelIDs {
		if _, err := tx.ExecContext(ctx, `INSERT INTO pr_labels (pr_id, label_id) VALUES (?, ?) ON CONFLICT DO NOTHING`, prID, lid); err != nil {
			return err
		}
	}
	return tx.Commit()
}

func (s *Store) IssueLabels(ctx context.Context, issueID int64) ([]*Label, error) {
	return s.labelsByJoin(ctx,
		`SELECT l.id, l.repo_id, l.name, l.color, l.description, l.created_at
		 FROM labels l JOIN issue_labels il ON il.label_id = l.id
		 WHERE il.issue_id = ?`, issueID)
}

func (s *Store) PRLabels(ctx context.Context, prID int64) ([]*Label, error) {
	return s.labelsByJoin(ctx,
		`SELECT l.id, l.repo_id, l.name, l.color, l.description, l.created_at
		 FROM labels l JOIN pr_labels pl ON pl.label_id = l.id
		 WHERE pl.pr_id = ?`, prID)
}

func (s *Store) labelsByJoin(ctx context.Context, q string, args ...any) ([]*Label, error) {
	rows, err := s.db.QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Label{}
	for rows.Next() {
		var l Label
		var created string
		if err := rows.Scan(&l.ID, &l.RepoID, &l.Name, &l.Color, &l.Description, &created); err != nil {
			return nil, err
		}
		l.CreatedAt = parseTime(created)
		out = append(out, &l)
	}
	return out, rows.Err()
}

// --- Milestones ---

type Milestone struct {
	ID          int64
	RepoID      int64
	Title       string
	Description string
	State       string // 'open' | 'closed'
	DueAt       *time.Time
	CreatedAt   time.Time
	ClosedAt    *time.Time
}

func (s *Store) CreateMilestone(ctx context.Context, repoID int64, title, desc string, dueAt *time.Time) (int64, error) {
	if title == "" {
		return 0, fmt.Errorf("title required")
	}
	var dueStr sql.NullString
	if dueAt != nil {
		dueStr = sql.NullString{Valid: true, String: dueAt.UTC().Format(time.RFC3339Nano)}
	}
	id, err := insertID(ctx, s.db,
		`INSERT INTO milestones (repo_id, title, description, state, due_at, created_at)
		 VALUES (?, ?, ?, 'open', ?, ?)`,
		repoID, title, desc, dueStr, nowUTC())
	if err != nil {
		return 0, err
	}
	return id, nil
}

func (s *Store) ListMilestones(ctx context.Context, repoID int64, state string) ([]*Milestone, error) {
	q := `SELECT id, repo_id, title, description, state, due_at, created_at, closed_at FROM milestones WHERE repo_id = ?`
	args := []any{repoID}
	if state == "open" || state == "closed" {
		q += ` AND state = ?`
		args = append(args, state)
	}
	q += ` ORDER BY created_at DESC`
	rows, err := s.db.QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Milestone{}
	for rows.Next() {
		var m Milestone
		var due, closed sql.NullString
		var created string
		if err := rows.Scan(&m.ID, &m.RepoID, &m.Title, &m.Description, &m.State, &due, &created, &closed); err != nil {
			return nil, err
		}
		m.CreatedAt = parseTime(created)
		if due.Valid {
			t := parseTime(due.String)
			m.DueAt = &t
		}
		if closed.Valid {
			t := parseTime(closed.String)
			m.ClosedAt = &t
		}
		out = append(out, &m)
	}
	return out, rows.Err()
}

func (s *Store) UpdateMilestoneState(ctx context.Context, repoID, id int64, state string) error {
	now := nowUTC()
	if state == "closed" {
		_, err := s.db.ExecContext(ctx,
			`UPDATE milestones SET state = ?, closed_at = ? WHERE id = ? AND repo_id = ?`,
			state, now, id, repoID)
		return err
	}
	_, err := s.db.ExecContext(ctx,
		`UPDATE milestones SET state = ?, closed_at = NULL WHERE id = ? AND repo_id = ?`,
		state, id, repoID)
	return err
}

func (s *Store) DeleteMilestone(ctx context.Context, repoID, id int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM milestones WHERE id = ? AND repo_id = ?`, id, repoID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// --- Reviewers ---

type Reviewer struct {
	UserID      int64
	Username    string
	State       string // 'pending' | 'approved' | 'changes_requested'
	RequestedAt time.Time
	DecidedAt   *time.Time
	HeadSHA     string
}

func (s *Store) RequestReviewer(ctx context.Context, prID, userID int64) error {
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO pr_reviewers (pr_id, user_id, state, requested_at) VALUES (?, ?, 'pending', ?)
		 ON CONFLICT(pr_id, user_id) DO NOTHING`,
		prID, userID, nowUTC())
	return err
}

func (s *Store) RemoveReviewer(ctx context.Context, prID, userID int64) error {
	res, err := s.db.ExecContext(ctx, `DELETE FROM pr_reviewers WHERE pr_id = ? AND user_id = ?`, prID, userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) SetReviewerState(ctx context.Context, prID, userID int64, state string) error {
	return s.SetReviewerStateAtHead(ctx, prID, userID, state, "")
}

func (s *Store) SetReviewerStateAtHead(ctx context.Context, prID, userID int64, state, head string) error {
	if state != "pending" && state != "approved" && state != "changes_requested" {
		return fmt.Errorf("invalid state")
	}
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`UPDATE pr_reviewers SET state = ?, decided_at = ?, head_sha_when_decided = ? WHERE pr_id = ? AND user_id = ?`,
		state, now, head, prID, userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) ListReviewers(ctx context.Context, prID int64) ([]*Reviewer, error) {
	rows, err := s.db.QueryContext(ctx, `
		SELECT r.user_id, u.username, r.state, r.requested_at, r.decided_at, r.head_sha_when_decided
		FROM pr_reviewers r JOIN users u ON u.id = r.user_id
		WHERE r.pr_id = ? ORDER BY u.username`, prID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Reviewer{}
	for rows.Next() {
		var r Reviewer
		var requested string
		var decided sql.NullString
		if err := rows.Scan(&r.UserID, &r.Username, &r.State, &requested, &decided, &r.HeadSHA); err != nil {
			return nil, err
		}
		r.RequestedAt = parseTime(requested)
		if decided.Valid {
			t := parseTime(decided.String)
			r.DecidedAt = &t
		}
		out = append(out, &r)
	}
	return out, rows.Err()
}

// --- Watches & notifications ---

func (s *Store) Watch(ctx context.Context, userID, repoID int64) error {
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO watches (user_id, repo_id, created_at) VALUES (?, ?, ?)
		 ON CONFLICT(user_id, repo_id) DO NOTHING`, userID, repoID, nowUTC())
	return err
}

func (s *Store) Unwatch(ctx context.Context, userID, repoID int64) error {
	_, err := s.db.ExecContext(ctx, `DELETE FROM watches WHERE user_id = ? AND repo_id = ?`, userID, repoID)
	return err
}

func (s *Store) IsWatching(ctx context.Context, userID, repoID int64) bool {
	if userID == 0 {
		return false
	}
	var n int
	_ = s.db.QueryRowContext(ctx, `SELECT 1 FROM watches WHERE user_id = ? AND repo_id = ?`, userID, repoID).Scan(&n)
	return n == 1
}

// WatchersOf returns user IDs subscribed to the repo (excluding the actor, who shouldn't
// be notified about their own action).
func (s *Store) WatchersOf(ctx context.Context, repoID, exceptUserID int64) ([]int64, error) {
	rows, err := s.db.QueryContext(ctx,
		`SELECT user_id FROM watches WHERE repo_id = ? AND user_id != ?`, repoID, exceptUserID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []int64{}
	for rows.Next() {
		var id int64
		if err := rows.Scan(&id); err != nil {
			return nil, err
		}
		out = append(out, id)
	}
	return out, rows.Err()
}

type Notification struct {
	ID        int64
	UserID    int64
	RepoID    *int64
	Kind      string
	Summary   string
	URL       string
	CreatedAt time.Time
	ReadAt    *time.Time
}

func (s *Store) Notify(ctx context.Context, userID int64, repoID *int64, kind, summary, url string) {
	var rid sql.NullInt64
	if repoID != nil {
		rid = sql.NullInt64{Valid: true, Int64: *repoID}
	}
	_, _ = s.db.ExecContext(ctx,
		`INSERT INTO notifications (user_id, repo_id, kind, summary, url, created_at) VALUES (?, ?, ?, ?, ?, ?)`,
		userID, rid, kind, summary, url, nowUTC())
}

func (s *Store) ListNotifications(ctx context.Context, userID int64, unreadOnly bool, limit int) ([]*Notification, error) {
	if limit <= 0 || limit > 200 {
		limit = 50
	}
	q := `SELECT id, user_id, repo_id, kind, summary, url, created_at, read_at
	      FROM notifications WHERE user_id = ?`
	args := []any{userID}
	if unreadOnly {
		q += ` AND read_at IS NULL`
	}
	q += ` ORDER BY created_at DESC LIMIT ?`
	args = append(args, limit)
	rows, err := s.db.QueryContext(ctx, q, args...)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	out := []*Notification{}
	for rows.Next() {
		var n Notification
		var rid sql.NullInt64
		var created string
		var read sql.NullString
		if err := rows.Scan(&n.ID, &n.UserID, &rid, &n.Kind, &n.Summary, &n.URL, &created, &read); err != nil {
			return nil, err
		}
		if rid.Valid {
			r := rid.Int64
			n.RepoID = &r
		}
		n.CreatedAt = parseTime(created)
		if read.Valid {
			t := parseTime(read.String)
			n.ReadAt = &t
		}
		out = append(out, &n)
	}
	return out, rows.Err()
}

func (s *Store) MarkNotificationRead(ctx context.Context, userID, id int64) error {
	res, err := s.db.ExecContext(ctx,
		`UPDATE notifications SET read_at = ? WHERE id = ? AND user_id = ?`,
		nowUTC(), id, userID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

func (s *Store) MarkAllNotificationsRead(ctx context.Context, userID int64) error {
	_, err := s.db.ExecContext(ctx,
		`UPDATE notifications SET read_at = ? WHERE user_id = ? AND read_at IS NULL`,
		nowUTC(), userID)
	return err
}

func (s *Store) UnreadNotificationCount(ctx context.Context, userID int64) int {
	var n int
	_ = s.db.QueryRowContext(ctx,
		`SELECT COUNT(*) FROM notifications WHERE user_id = ? AND read_at IS NULL`, userID).Scan(&n)
	return n
}
