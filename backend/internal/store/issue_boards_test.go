package store

import (
	"context"
	"testing"
)

func setupBoardEnv(t *testing.T) (*Store, context.Context, int64, int64) {
	t.Helper()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	return st, ctx, uid, repoID
}

func TestIssueBoard_CreateListDelete(t *testing.T) {
	t.Parallel()
	st, ctx, _, repoID := setupBoardEnv(t)

	b, err := st.CreateIssueBoard(ctx, repoID, "Sprint 1", "Q3 planning")
	if err != nil {
		t.Fatalf("CreateIssueBoard: %v", err)
	}
	if b.Name != "Sprint 1" {
		t.Errorf("name: %q", b.Name)
	}

	list, _ := st.ListIssueBoards(ctx, repoID)
	if len(list) != 1 {
		t.Errorf("ListIssueBoards = %d, want 1", len(list))
	}

	if err := st.DeleteIssueBoard(ctx, repoID, b.ID); err != nil {
		t.Fatalf("DeleteIssueBoard: %v", err)
	}
	list, _ = st.ListIssueBoards(ctx, repoID)
	if len(list) != 0 {
		t.Errorf("after delete: %d boards, want 0", len(list))
	}
}

func TestBoardColumn_StateAndLabelMutuallyExclusive(t *testing.T) {
	t.Parallel()
	st, ctx, _, repoID := setupBoardEnv(t)
	b, _ := st.CreateIssueBoard(ctx, repoID, "B", "")
	labelID, _ := st.CreateLabel(ctx, repoID, "in-progress", "#fff", "")

	_, err := st.CreateBoardColumn(ctx, b.ID, "Both", &labelID, "open", 0)
	if err == nil {
		t.Error("expected error: column cannot have both label_id and state")
	}
	if _, err := st.CreateBoardColumn(ctx, b.ID, "OK label-only", &labelID, "", 0); err != nil {
		t.Errorf("label-only column should be OK: %v", err)
	}
	if _, err := st.CreateBoardColumn(ctx, b.ID, "OK state-only", nil, "closed", 1); err != nil {
		t.Errorf("state-only column should be OK: %v", err)
	}
	if _, err := st.CreateBoardColumn(ctx, b.ID, "Bad state", nil, "weird", 2); err == nil {
		t.Error("invalid state should error")
	}
}

func TestBoardCard_PlaceMoveRemove(t *testing.T) {
	t.Parallel()
	st, ctx, uid, repoID := setupBoardEnv(t)
	b, _ := st.CreateIssueBoard(ctx, repoID, "B", "")
	col1, _ := st.CreateBoardColumn(ctx, b.ID, "Todo", nil, "", 0)
	col2, _ := st.CreateBoardColumn(ctx, b.ID, "Done", nil, "", 1)
	iss, _ := st.CreateIssue(ctx, repoID, uid, "bug", "fix it")

	// Place on col1.
	if err := st.PlaceCard(ctx, b.ID, col1.ID, iss.ID, 1.0); err != nil {
		t.Fatalf("PlaceCard: %v", err)
	}
	c1, _ := st.ListCardsForColumn(ctx, col1.ID)
	if len(c1) != 1 || c1[0].IssueID != iss.ID {
		t.Errorf("col1 should have the card, got %d", len(c1))
	}

	// Move to col2 (upsert).
	if err := st.PlaceCard(ctx, b.ID, col2.ID, iss.ID, 1.0); err != nil {
		t.Fatalf("re-place: %v", err)
	}
	c1, _ = st.ListCardsForColumn(ctx, col1.ID)
	c2, _ := st.ListCardsForColumn(ctx, col2.ID)
	if len(c1) != 0 || len(c2) != 1 {
		t.Errorf("after move: col1=%d col2=%d, want 0 1", len(c1), len(c2))
	}

	// Remove.
	if err := st.RemoveCard(ctx, b.ID, iss.ID); err != nil {
		t.Fatalf("RemoveCard: %v", err)
	}
	c2, _ = st.ListCardsForColumn(ctx, col2.ID)
	if len(c2) != 0 {
		t.Errorf("after remove: col2=%d, want 0", len(c2))
	}
}

func TestListIssuesByLabel(t *testing.T) {
	t.Parallel()
	st, ctx, uid, repoID := setupBoardEnv(t)
	labelID, _ := st.CreateLabel(ctx, repoID, "bug", "#f00", "")

	i1, _ := st.CreateIssue(ctx, repoID, uid, "title-1", "")
	i2, _ := st.CreateIssue(ctx, repoID, uid, "title-2", "")
	_, _ = st.CreateIssue(ctx, repoID, uid, "no-label", "")
	if err := st.SetIssueLabels(ctx, i1.ID, []int64{labelID}); err != nil {
		t.Fatal(err)
	}
	if err := st.SetIssueLabels(ctx, i2.ID, []int64{labelID}); err != nil {
		t.Fatal(err)
	}

	got, err := st.ListIssuesByLabel(ctx, repoID, labelID)
	if err != nil {
		t.Fatalf("ListIssuesByLabel: %v", err)
	}
	if len(got) != 2 {
		t.Errorf("expected 2 issues with label, got %d", len(got))
	}
}
