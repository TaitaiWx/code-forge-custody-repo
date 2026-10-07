package http

import (
	"encoding/json"
	"errors"
	"net/http"
	"strconv"

	"github.com/fengwenxuan/forged/internal/auth"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/go-chi/chi/v5"
)

// Issue boards — repo-scoped kanban built on top of existing issues + labels.
//
//   GET    /api/repos/{o}/{n}/boards                           list boards
//   POST   /api/repos/{o}/{n}/boards                           create board
//   GET    /api/repos/{o}/{n}/boards/{board_id}                board detail (cols + cards)
//   DELETE /api/repos/{o}/{n}/boards/{board_id}
//
//   POST   /api/repos/{o}/{n}/boards/{board_id}/columns        add column
//   DELETE /api/repos/{o}/{n}/boards/{board_id}/columns/{col_id}
//   POST   /api/repos/{o}/{n}/boards/{board_id}/cards          move/place a card
//   DELETE /api/repos/{o}/{n}/boards/{board_id}/cards/{issue_id}
//
// Permission model: read for list/view, write for everything else.

type createBoardReq struct {
	Name        string `json:"name"`
	Description string `json:"description"`
	// If true, seed three columns (Backlog/Doing/Done) bound to the open + a
	// 'doing' label + closed state. Saves the user one extra HTTP call per
	// new board.
	SeedDefault bool `json:"seed_default"`
}

func (h *Handler) handleCreateIssueBoard(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	var req createBoardReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Name == "" {
		writeError(w, http.StatusBadRequest, "name required")
		return
	}
	b, err := h.store.CreateIssueBoard(r.Context(), repo.ID, req.Name, req.Description)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	if req.SeedDefault {
		_, _ = h.store.CreateBoardColumn(r.Context(), b.ID, "Backlog", nil, "open", 0)
		_, _ = h.store.CreateBoardColumn(r.Context(), b.ID, "Doing", nil, "", 1)
		_, _ = h.store.CreateBoardColumn(r.Context(), b.ID, "Done", nil, "closed", 2)
	}
	writeJSON(w, http.StatusCreated, b)
}

func (h *Handler) handleListIssueBoards(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "read access required")
		return
	}
	boards, err := h.store.ListIssueBoards(r.Context(), repo.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	writeJSON(w, http.StatusOK, boards)
}

// handleGetIssueBoard returns the board + all columns + all issues that
// belong in each column. Resolves auto-membership columns (label / state)
// against the live issue list so the API consumer has everything it needs
// to render the board in one round-trip.
func (h *Handler) handleGetIssueBoard(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, false)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanRead(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "read access required")
		return
	}
	boardID := mustInt64Param(w, r, "board_id")
	if boardID == 0 {
		return
	}
	b, err := h.store.GetIssueBoard(r.Context(), boardID)
	if err != nil || b == nil || b.RepoID != repo.ID {
		writeError(w, http.StatusNotFound, "board not found")
		return
	}
	cols, err := h.store.ListBoardColumns(r.Context(), b.ID)
	if err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}

	// For each column, decide which issues live in it.
	out := map[string]any{
		"board":   b,
		"columns": make([]map[string]any, 0, len(cols)),
	}
	for _, c := range cols {
		issues, err := h.resolveBoardColumnIssues(r, repo.ID, b.ID, c)
		if err != nil {
			writeError(w, http.StatusInternalServerError, err.Error())
			return
		}
		out["columns"] = append(out["columns"].([]map[string]any), map[string]any{
			"column": c,
			"issues": issues,
		})
	}
	writeJSON(w, http.StatusOK, out)
}

// resolveBoardColumnIssues returns the issues that belong in this column,
// according to its membership rule:
//   - LabelID != nil → issues carrying that label
//   - State != ""    → issues in that state (open / closed)
//   - else           → only manually-placed cards (issue_board_cards rows)
func (h *Handler) resolveBoardColumnIssues(r *http.Request, repoID, boardID int64, c *store.IssueBoardColumn) ([]map[string]any, error) {
	ctx := r.Context()
	var issues []*store.Issue
	switch {
	case c.LabelID != nil:
		ids, err := h.store.ListIssuesByLabel(ctx, repoID, *c.LabelID)
		if err != nil {
			return nil, err
		}
		issues = ids
	case c.State != "":
		all, err := h.store.ListIssues(ctx, repoID, c.State)
		if err != nil {
			return nil, err
		}
		issues = all
	default:
		cards, err := h.store.ListCardsForColumn(ctx, c.ID)
		if err != nil {
			return nil, err
		}
		for _, card := range cards {
			iss, err := h.store.GetIssueByID(ctx, card.IssueID)
			if err == nil && iss != nil {
				issues = append(issues, iss)
			}
		}
	}
	out := make([]map[string]any, 0, len(issues))
	for _, i := range issues {
		out = append(out, map[string]any{
			"id":     i.ID,
			"number": i.Number,
			"title":  i.Title,
			"state":  i.State,
			"author": i.AuthorName,
		})
	}
	return out, nil
}

func (h *Handler) handleDeleteIssueBoard(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	boardID := mustInt64Param(w, r, "board_id")
	if boardID == 0 {
		return
	}
	if err := h.store.DeleteIssueBoard(r.Context(), repo.ID, boardID); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "board not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type addColumnReq struct {
	Title    string `json:"title"`
	LabelID  *int64 `json:"label_id"`
	State    string `json:"state"`
	Position int    `json:"position"`
}

func (h *Handler) handleAddBoardColumn(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	boardID := mustInt64Param(w, r, "board_id")
	if boardID == 0 {
		return
	}
	var req addColumnReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.Title == "" {
		writeError(w, http.StatusBadRequest, "title required")
		return
	}
	col, err := h.store.CreateBoardColumn(r.Context(), boardID, req.Title, req.LabelID, req.State, req.Position)
	if err != nil {
		writeError(w, http.StatusBadRequest, err.Error())
		return
	}
	writeJSON(w, http.StatusCreated, col)
}

func (h *Handler) handleDeleteBoardColumn(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	_ = repo
	boardID := mustInt64Param(w, r, "board_id")
	colID := mustInt64Param(w, r, "col_id")
	if boardID == 0 || colID == 0 {
		return
	}
	if err := h.store.DeleteBoardColumn(r.Context(), boardID, colID); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "column not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

type placeCardReq struct {
	ColumnID int64   `json:"column_id"`
	IssueID  int64   `json:"issue_id"`
	Position float64 `json:"position"`
}

func (h *Handler) handlePlaceCard(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	_ = repo
	boardID := mustInt64Param(w, r, "board_id")
	if boardID == 0 {
		return
	}
	var req placeCardReq
	if err := json.NewDecoder(r.Body).Decode(&req); err != nil {
		writeError(w, http.StatusBadRequest, "invalid json")
		return
	}
	if req.ColumnID == 0 || req.IssueID == 0 {
		writeError(w, http.StatusBadRequest, "column_id and issue_id required")
		return
	}
	if err := h.store.PlaceCard(r.Context(), boardID, req.ColumnID, req.IssueID, req.Position); err != nil {
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func (h *Handler) handleRemoveCard(w http.ResponseWriter, r *http.Request) {
	repo, ok := h.loadRepo(w, r, true)
	if !ok {
		return
	}
	u := auth.FromContext(r.Context())
	if !h.store.CanWrite(r.Context(), repo, u.ID, u.IsAdmin) {
		writeError(w, http.StatusForbidden, "write access required")
		return
	}
	_ = repo
	boardID := mustInt64Param(w, r, "board_id")
	issueID := mustInt64Param(w, r, "issue_id")
	if boardID == 0 || issueID == 0 {
		return
	}
	if err := h.store.RemoveCard(r.Context(), boardID, issueID); err != nil {
		if errors.Is(err, store.ErrNotFound) {
			writeError(w, http.StatusNotFound, "card not found")
			return
		}
		writeError(w, http.StatusInternalServerError, err.Error())
		return
	}
	w.WriteHeader(http.StatusNoContent)
}

func mustInt64Param(w http.ResponseWriter, r *http.Request, name string) int64 {
	raw := chi.URLParam(r, name)
	n, err := strconv.ParseInt(raw, 10, 64)
	if err != nil || n <= 0 {
		writeError(w, http.StatusBadRequest, "invalid "+name)
		return 0
	}
	return n
}
