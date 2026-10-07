-- Migration 0026: Issue boards (kanban). Like GitLab's project boards: a
-- board is a sliced view of repo issues, organized into columns; each column
-- is backed by a label or by issue state. Card position is per-column.
--
-- Data model is deliberately minimal — no per-card cover images, votes,
-- swimlanes. The intent is "if someone needs Trello-like planning on top of
-- their repo's issues, they can have it"; deeper PM features belong in a
-- dedicated PM tool, not the code platform.

CREATE TABLE IF NOT EXISTS issue_boards (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    repo_id     INTEGER NOT NULL REFERENCES repos(id) ON DELETE CASCADE,
    name        TEXT    NOT NULL,
    description TEXT    NOT NULL DEFAULT '',
    created_at  TEXT    NOT NULL,
    updated_at  TEXT    NOT NULL,
    UNIQUE (repo_id, name)
);
CREATE INDEX IF NOT EXISTS idx_issue_boards_repo ON issue_boards(repo_id);

CREATE TABLE IF NOT EXISTS issue_board_columns (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    board_id   INTEGER NOT NULL REFERENCES issue_boards(id) ON DELETE CASCADE,
    title      TEXT    NOT NULL,
    -- Membership rule. Exactly one of:
    --   label_id IS NOT NULL → issues carrying this label appear here
    --   state    IN ('open','closed') → issues in this state appear here
    -- Both NULL means "manual placement only" — issues land via drag/drop and
    -- their column id is stored in issue_board_cards below.
    label_id   INTEGER REFERENCES labels(id) ON DELETE SET NULL,
    state      TEXT    NOT NULL DEFAULT '',
    -- Column order within the board. The first column (lowest position) is
    -- conventionally "Backlog"; the last is "Done".
    position   INTEGER NOT NULL DEFAULT 0,
    created_at TEXT    NOT NULL
);
CREATE INDEX IF NOT EXISTS idx_issue_board_columns_board ON issue_board_columns(board_id, position);

-- Manual placement cards: only present when a card was explicitly dragged to
-- a column. For columns backed by label_id / state, the column membership is
-- computed on the fly from the issue's labels/state.
CREATE TABLE IF NOT EXISTS issue_board_cards (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    board_id   INTEGER NOT NULL REFERENCES issue_boards(id) ON DELETE CASCADE,
    column_id  INTEGER NOT NULL REFERENCES issue_board_columns(id) ON DELETE CASCADE,
    issue_id   INTEGER NOT NULL REFERENCES issues(id) ON DELETE CASCADE,
    -- Lex-order within the column. We use sparse floats (1.0, 2.0, 3.0, ...)
    -- to allow inserting between two cards without renumbering. When the
    -- gap closes (any two adjacent positions differ by < 0.0001) the column
    -- is rebalanced.
    position   REAL    NOT NULL DEFAULT 0,
    updated_at TEXT    NOT NULL,
    UNIQUE (board_id, issue_id)
);
CREATE INDEX IF NOT EXISTS idx_issue_board_cards_col ON issue_board_cards(column_id, position);
