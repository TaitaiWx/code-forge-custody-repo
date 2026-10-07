package store

import (
	"context"
	"database/sql"
	"errors"
	"fmt"
	"time"
)

// IssueBoard is one project board (kanban). JSON tags are required — they
// are the wire contract every front-end / CLI / third-party tool consumes.
// Skipping them once let a "/api/repos/.../boards" response leak Go field
// names (ID, RepoID), which broke every client that assumed snake_case.
type IssueBoard struct {
	ID          int64     `json:"id"`
	RepoID      int64     `json:"repo_id"`
	Name        string    `json:"name"`
	Description string    `json:"description"`
	CreatedAt   time.Time `json:"created_at"`
	UpdatedAt   time.Time `json:"updated_at"`
}

// IssueBoardColumn is one column on a board. Membership rule is exactly one
// of: LabelID set, State set, or both unset (manual-only column).
type IssueBoardColumn struct {
	ID        int64     `json:"id"`
	BoardID   int64     `json:"board_id"`
	Title     string    `json:"title"`
	LabelID   *int64    `json:"label_id"`
	State     string    `json:"state"` // "" | "open" | "closed"
	Position  int       `json:"position"`
	CreatedAt time.Time `json:"created_at"`
}

// IssueBoardCard tracks the position of an issue inside a manual-placement
// column. Auto-membership columns (LabelID / State) don't have card rows.
type IssueBoardCard struct {
	ID        int64     `json:"id"`
	BoardID   int64     `json:"board_id"`
	ColumnID  int64     `json:"column_id"`
	IssueID   int64     `json:"issue_id"`
	Position  float64   `json:"position"`
	UpdatedAt time.Time `json:"updated_at"`
}

// CreateIssueBoard adds a new board. The DEFAULT seed columns (Backlog,
// Doing, Done) are added by the caller via CreateBoardColumn — keeping this
// method narrow makes API mocking easier.
func (s *Store) CreateIssueBoard(ctx context.Context, repoID int64, name, desc string) (*IssueBoard, error) {
	now := nowUTC()
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO issue_boards (repo_id, name, description, created_at, updated_at)
		 VALUES (?, ?, ?, ?, ?)`,
		repoID, name, desc, now, now)
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()
	return &IssueBoard{
		ID: id, RepoID: repoID, Name: name, Description: desc,
		CreatedAt: parseTime(now), UpdatedAt: parseTime(now),
	}, nil
}

func (s *Store) ListIssueBoards(ctx context.Context, repoID int64) ([]*IssueBoard, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, repo_id, name, description, created_at, updated_at
		 FROM issue_boards WHERE repo_id = ? ORDER BY name`, repoID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*IssueBoard
	for rows.Next() {
		b, err := scanIssueBoard(rows)
		if err != nil {
			return nil, err
		}
		out = append(out, b)
	}
	return out, rows.Err()
}

func (s *Store) GetIssueBoard(ctx context.Context, id int64) (*IssueBoard, error) {
	row := s.readDB().QueryRowContext(ctx,
		`SELECT id, repo_id, name, description, created_at, updated_at
		 FROM issue_boards WHERE id = ?`, id)
	return scanIssueBoard(row)
}

func (s *Store) DeleteIssueBoard(ctx context.Context, repoID, id int64) error {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM issue_boards WHERE id = ? AND repo_id = ?`, id, repoID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// CreateBoardColumn adds a column. The caller is responsible for choosing the
// position (typically max+1) — that keeps the API stupid + composable.
func (s *Store) CreateBoardColumn(ctx context.Context, boardID int64, title string, labelID *int64, state string, position int) (*IssueBoardColumn, error) {
	if state != "" && state != "open" && state != "closed" {
		return nil, fmt.Errorf("state must be one of: '', open, closed")
	}
	if labelID != nil && state != "" {
		return nil, fmt.Errorf("column cannot have both label_id and state")
	}
	res, err := s.db.ExecContext(ctx,
		`INSERT INTO issue_board_columns (board_id, title, label_id, state, position, created_at)
		 VALUES (?, ?, ?, ?, ?, ?)`,
		boardID, title, labelID, state, position, nowUTC())
	if err != nil {
		return nil, err
	}
	id, _ := res.LastInsertId()
	return &IssueBoardColumn{
		ID: id, BoardID: boardID, Title: title, LabelID: labelID,
		State: state, Position: position, CreatedAt: time.Now().UTC(),
	}, nil
}

func (s *Store) ListBoardColumns(ctx context.Context, boardID int64) ([]*IssueBoardColumn, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, board_id, title, label_id, state, position, created_at
		 FROM issue_board_columns WHERE board_id = ? ORDER BY position, id`, boardID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*IssueBoardColumn
	for rows.Next() {
		var c IssueBoardColumn
		var labelID sql.NullInt64
		var created string
		if err := rows.Scan(&c.ID, &c.BoardID, &c.Title, &labelID, &c.State, &c.Position, &created); err != nil {
			return nil, err
		}
		if labelID.Valid {
			v := labelID.Int64
			c.LabelID = &v
		}
		c.CreatedAt = parseTime(created)
		out = append(out, &c)
	}
	return out, rows.Err()
}

func (s *Store) DeleteBoardColumn(ctx context.Context, boardID, id int64) error {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM issue_board_columns WHERE id = ? AND board_id = ?`, id, boardID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// PlaceCard moves an issue to a specific column at a specific position. If
// the issue is already on the board, it's moved; otherwise added.
//
// Position uses sparse floats so insertion between two cards never requires
// renumbering the rest of the column. The caller computes the new position
// as the midpoint between the two cards it should land between.
func (s *Store) PlaceCard(ctx context.Context, boardID, columnID, issueID int64, position float64) error {
	_, err := s.db.ExecContext(ctx,
		`INSERT INTO issue_board_cards (board_id, column_id, issue_id, position, updated_at)
		 VALUES (?, ?, ?, ?, ?)
		 ON CONFLICT (board_id, issue_id) DO UPDATE SET
		   column_id = excluded.column_id,
		   position  = excluded.position,
		   updated_at = excluded.updated_at`,
		boardID, columnID, issueID, position, nowUTC())
	return err
}

func (s *Store) RemoveCard(ctx context.Context, boardID, issueID int64) error {
	res, err := s.db.ExecContext(ctx,
		`DELETE FROM issue_board_cards WHERE board_id = ? AND issue_id = ?`, boardID, issueID)
	if err != nil {
		return err
	}
	if n, _ := res.RowsAffected(); n == 0 {
		return ErrNotFound
	}
	return nil
}

// ListCardsForColumn returns the manually-placed cards for one column, in
// position order. Auto-membership rows (label / state columns) are computed
// separately by the handler.
func (s *Store) ListCardsForColumn(ctx context.Context, columnID int64) ([]*IssueBoardCard, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT id, board_id, column_id, issue_id, position, updated_at
		 FROM issue_board_cards WHERE column_id = ? ORDER BY position, id`, columnID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*IssueBoardCard
	for rows.Next() {
		var c IssueBoardCard
		var updated string
		if err := rows.Scan(&c.ID, &c.BoardID, &c.ColumnID, &c.IssueID, &c.Position, &updated); err != nil {
			return nil, err
		}
		c.UpdatedAt = parseTime(updated)
		out = append(out, &c)
	}
	return out, rows.Err()
}

// ListIssuesByLabel returns every issue on the repo that carries a given
// label, regardless of state. Used by board columns whose membership rule is
// "issues tagged X".
func (s *Store) ListIssuesByLabel(ctx context.Context, repoID, labelID int64) ([]*Issue, error) {
	rows, err := s.readDB().QueryContext(ctx,
		`SELECT i.id, i.repo_id, i.number, i.title, i.description, i.state,
		        i.author_id, COALESCE(u.username, ''),
		        i.created_at, i.updated_at, i.closed_at
		   FROM issues i
		   JOIN issue_labels il ON il.issue_id = i.id
		   LEFT JOIN users u ON u.id = i.author_id
		  WHERE i.repo_id = ? AND il.label_id = ?
		  ORDER BY i.number DESC`,
		repoID, labelID)
	if err != nil {
		return nil, err
	}
	defer rows.Close()
	var out []*Issue
	for rows.Next() {
		var i Issue
		var created, updated string
		var closed sql.NullString
		if err := rows.Scan(&i.ID, &i.RepoID, &i.Number, &i.Title, &i.Description, &i.State,
			&i.AuthorID, &i.AuthorName,
			&created, &updated, &closed,
		); err != nil {
			return nil, err
		}
		i.CreatedAt = parseTime(created)
		i.UpdatedAt = parseTime(updated)
		if closed.Valid {
			t := parseTime(closed.String)
			i.ClosedAt = &t
		}
		out = append(out, &i)
	}
	return out, rows.Err()
}

func scanIssueBoard(rs rowScanner) (*IssueBoard, error) {
	var b IssueBoard
	var created, updated string
	if err := rs.Scan(&b.ID, &b.RepoID, &b.Name, &b.Description, &created, &updated); err != nil {
		if errors.Is(err, sql.ErrNoRows) {
			return nil, ErrNotFound
		}
		return nil, err
	}
	b.CreatedAt = parseTime(created)
	b.UpdatedAt = parseTime(updated)
	return &b, nil
}
