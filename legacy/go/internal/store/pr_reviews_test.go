package store

import (
	"context"
	"errors"
	"testing"
)

// setupPRForReview seeds a PR with one author + one assigned reviewer so the
// review-flow tests can focus on the verdict / threading / dismissal logic
// without duplicating boilerplate.
func setupPRForReview(t *testing.T) (st *Store, ctx context.Context, prID int64, authorID, reviewerID int64) {
	t.Helper()
	st = newTestStore(t)
	ctx = context.Background()
	authorID, _ = st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	reviewerID, _ = st.CreateUser(ctx, "bob", "b@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, authorID, "r", "", false)
	pr, err := st.CreatePR(ctx, repoID, authorID, "fix", "", "feat", "main")
	if err != nil {
		t.Fatalf("CreatePR: %v", err)
	}
	if err := st.RequestReviewer(ctx, pr.ID, reviewerID); err != nil {
		t.Fatalf("RequestReviewer: %v", err)
	}
	return st, ctx, pr.ID, authorID, reviewerID
}

func TestSubmitPRReview_ApproveMovesReviewerState(t *testing.T) {
	t.Parallel()
	st, ctx, prID, _, reviewerID := setupPRForReview(t)

	review, comments, err := st.SubmitPRReview(ctx, prID, reviewerID,
		"approve", "looks good", "abc123",
		[]PendingComment{{File: "main.go", Line: 42, Side: "new", Body: "nit: rename"}})
	if err != nil {
		t.Fatalf("SubmitPRReview: %v", err)
	}
	if review.ID == 0 {
		t.Error("expected non-zero review id")
	}
	if review.Verdict != "approve" {
		t.Errorf("verdict = %q, want approve", review.Verdict)
	}
	if len(comments) != 1 {
		t.Fatalf("comments = %d, want 1", len(comments))
	}
	if comments[0].ReviewID != review.ID {
		t.Errorf("comment.ReviewID = %d, want %d", comments[0].ReviewID, review.ID)
	}

	sum, _ := st.PRReviewState(ctx, prID)
	if sum.Approved != 1 || sum.Pending != 0 {
		t.Errorf("after approve: approved=%d pending=%d, want 1,0", sum.Approved, sum.Pending)
	}
}

func TestSubmitPRReview_RequestChangesMovesReviewerState(t *testing.T) {
	t.Parallel()
	st, ctx, prID, _, reviewerID := setupPRForReview(t)

	_, _, err := st.SubmitPRReview(ctx, prID, reviewerID,
		"request_changes", "needs work", "abc123", nil)
	if err != nil {
		t.Fatalf("SubmitPRReview: %v", err)
	}
	sum, _ := st.PRReviewState(ctx, prID)
	if sum.ChangesRequested != 1 {
		t.Errorf("after request_changes: changes_requested=%d, want 1", sum.ChangesRequested)
	}
}

func TestSubmitPRReview_CommentVerdictDoesNotChangeReviewerState(t *testing.T) {
	t.Parallel()
	st, ctx, prID, _, reviewerID := setupPRForReview(t)

	_, _, err := st.SubmitPRReview(ctx, prID, reviewerID,
		"comment", "fyi", "abc123",
		[]PendingComment{{File: "x.go", Line: 1, Side: "new", Body: "?"}})
	if err != nil {
		t.Fatalf("SubmitPRReview: %v", err)
	}
	sum, _ := st.PRReviewState(ctx, prID)
	if sum.Approved != 0 || sum.ChangesRequested != 0 {
		t.Errorf("comment verdict must not move reviewer state, got approved=%d changes_requested=%d",
			sum.Approved, sum.ChangesRequested)
	}
	if sum.Pending != 1 {
		t.Errorf("pending count should remain 1, got %d", sum.Pending)
	}
}

func TestSubmitPRReview_InvalidVerdict(t *testing.T) {
	t.Parallel()
	st, ctx, prID, _, reviewerID := setupPRForReview(t)
	if _, _, err := st.SubmitPRReview(ctx, prID, reviewerID, "lgtm", "", "", nil); err == nil {
		t.Error("expected error for invalid verdict")
	}
}

func TestSubmitPRReview_RollsBackOnInvalidComment(t *testing.T) {
	t.Parallel()
	// A failing comment insert (e.g., a constraint violation) must NOT leave
	// a half-committed pr_reviews row. This is the entire reason we wrap
	// SubmitPRReview in a transaction.
	st, ctx, prID, _, _ := setupPRForReview(t)

	// Use a deliberately invalid pr_id by hand-crafting a PendingComment with
	// a constraint we can violate. The cleanest violation here is "no foreign
	// pr exists" — but the SubmitPRReview signature locks pr_id, so we test
	// rollback by injecting a non-existent author_id via direct comparison
	// against rev counts.
	before := 0
	_ = st.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM pr_reviews WHERE pr_id = ?`, prID).Scan(&before)

	// An author with no matching user row would fail FK on pr_reviews.
	if _, _, err := st.SubmitPRReview(ctx, prID, 99999, "approve", "", "", nil); err == nil {
		t.Error("expected FK error on invalid author")
	}

	var after int
	_ = st.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM pr_reviews WHERE pr_id = ?`, prID).Scan(&after)
	if after != before {
		t.Errorf("transaction did not roll back: review count went from %d to %d", before, after)
	}
}

func TestResolveAndUnresolveThread(t *testing.T) {
	t.Parallel()
	st, ctx, prID, _, reviewerID := setupPRForReview(t)
	// Seed two comments on the SAME thread (file=main.go, line=42) and one
	// on a different thread.
	_, _, _ = st.SubmitPRReview(ctx, prID, reviewerID, "comment", "", "abc",
		[]PendingComment{
			{File: "main.go", Line: 42, Side: "new", Body: "first comment"},
			{File: "main.go", Line: 42, Side: "new", Body: "second comment"},
			{File: "other.go", Line: 1, Side: "new", Body: "elsewhere"},
		})

	n, err := st.ResolveReviewThread(ctx, prID, "main.go", 42, reviewerID)
	if err != nil {
		t.Fatalf("ResolveReviewThread: %v", err)
	}
	if n != 2 {
		t.Errorf("resolved %d comments, want 2 (the two on main.go:42)", n)
	}

	// Idempotent: resolving an already-resolved thread is a 0-affected no-op.
	n, _ = st.ResolveReviewThread(ctx, prID, "main.go", 42, reviewerID)
	if n != 0 {
		t.Errorf("second resolve should be no-op, affected = %d", n)
	}

	// Unresolved-thread count: 1 (the unresolved other.go:1 comment).
	unresolved, _ := st.UnresolvedThreadCount(ctx, prID)
	if unresolved != 1 {
		t.Errorf("unresolved thread count = %d, want 1", unresolved)
	}

	// Unresolve clears it.
	n, _ = st.UnresolveReviewThread(ctx, prID, "main.go", 42)
	if n != 2 {
		t.Errorf("unresolve affected %d, want 2", n)
	}
	unresolved, _ = st.UnresolvedThreadCount(ctx, prID)
	if unresolved != 2 {
		t.Errorf("after unresolve, unresolved threads = %d, want 2", unresolved)
	}
}

func TestDismissStaleApprovals(t *testing.T) {
	t.Parallel()
	st, ctx, prID, _, reviewerID := setupPRForReview(t)
	// Approve at head abc123.
	if _, _, err := st.SubmitPRReview(ctx, prID, reviewerID, "approve", "", "abc123", nil); err != nil {
		t.Fatalf("approve: %v", err)
	}

	// Same head: no dismissal.
	n, err := st.DismissStaleApprovals(ctx, prID, "abc123", 0)
	if err != nil {
		t.Fatalf("DismissStaleApprovals same head: %v", err)
	}
	if n != 0 {
		t.Errorf("same-head dismiss returned %d, want 0", n)
	}

	// New head: dismiss.
	n, err = st.DismissStaleApprovals(ctx, prID, "def456", 0)
	if err != nil {
		t.Fatalf("DismissStaleApprovals new head: %v", err)
	}
	if n != 1 {
		t.Errorf("new-head dismiss returned %d, want 1", n)
	}
	sum, _ := st.PRReviewState(ctx, prID)
	if sum.Approved != 0 || sum.Pending != 1 {
		t.Errorf("after stale dismiss: approved=%d pending=%d, want 0,1", sum.Approved, sum.Pending)
	}

	// Audit row recorded.
	var rowCount int
	_ = st.db.QueryRowContext(ctx, `SELECT COUNT(*) FROM pr_review_dismissals WHERE pr_id = ?`, prID).Scan(&rowCount)
	if rowCount != 1 {
		t.Errorf("dismissal audit rows = %d, want 1", rowCount)
	}
}

func TestDismissStaleApprovals_RequiresHeadSHA(t *testing.T) {
	t.Parallel()
	st, ctx, prID, _, _ := setupPRForReview(t)
	if _, err := st.DismissStaleApprovals(ctx, prID, "", 0); err == nil {
		t.Error("expected error when currentHeadSHA empty")
	}
}

func TestDismissReview(t *testing.T) {
	t.Parallel()
	st, ctx, prID, authorID, reviewerID := setupPRForReview(t)
	_, _, _ = st.SubmitPRReview(ctx, prID, reviewerID, "request_changes", "no", "abc", nil)

	if err := st.DismissReview(ctx, prID, reviewerID, authorID, "reviewer afk"); err != nil {
		t.Fatalf("DismissReview: %v", err)
	}
	sum, _ := st.PRReviewState(ctx, prID)
	if sum.ChangesRequested != 0 || sum.Pending != 1 {
		t.Errorf("after dismiss: changes_requested=%d pending=%d, want 0,1",
			sum.ChangesRequested, sum.Pending)
	}

	// Audit row recorded with the reason.
	var reason string
	_ = st.db.QueryRowContext(ctx,
		`SELECT reason FROM pr_review_dismissals WHERE pr_id = ? AND reviewer_id = ?`,
		prID, reviewerID).Scan(&reason)
	if reason != "reviewer afk" {
		t.Errorf("audit reason = %q, want %q", reason, "reviewer afk")
	}
}

func TestDismissReview_NotFoundWhenNoSuchReviewer(t *testing.T) {
	t.Parallel()
	st, ctx, prID, authorID, _ := setupPRForReview(t)
	err := st.DismissReview(ctx, prID, 99999, authorID, "")
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("expected ErrNotFound, got %v", err)
	}
}

func TestMarkReviewerAsCodeowner(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	author, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	owner, _ := st.CreateUser(ctx, "owner", "o@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, author, "r", "", false)
	pr, _ := st.CreatePR(ctx, repoID, author, "x", "", "feat", "main")

	if err := st.MarkReviewerAsCodeowner(ctx, pr.ID, owner); err != nil {
		t.Fatalf("MarkReviewerAsCodeowner: %v", err)
	}
	sum, _ := st.PRReviewState(ctx, pr.ID)
	if sum.CodeownerTotal != 1 {
		t.Errorf("CodeownerTotal = %d, want 1", sum.CodeownerTotal)
	}
	if sum.CodeownerApproved != 0 {
		t.Errorf("CodeownerApproved (before approval) = %d, want 0", sum.CodeownerApproved)
	}

	// Approving via SubmitPRReview must keep the codeowner flag.
	_, _, _ = st.SubmitPRReview(ctx, pr.ID, owner, "approve", "", "abc", nil)
	sum, _ = st.PRReviewState(ctx, pr.ID)
	if sum.CodeownerApproved != 1 {
		t.Errorf("CodeownerApproved after approve = %d, want 1", sum.CodeownerApproved)
	}

	// Calling MarkReviewerAsCodeowner again is idempotent (upsert).
	if err := st.MarkReviewerAsCodeowner(ctx, pr.ID, owner); err != nil {
		t.Fatalf("idempotent MarkReviewerAsCodeowner: %v", err)
	}
	sum, _ = st.PRReviewState(ctx, pr.ID)
	if sum.CodeownerTotal != 1 {
		t.Errorf("after second mark, CodeownerTotal = %d, want 1", sum.CodeownerTotal)
	}
}

func TestProtectionExtendedFields_PersistAndLoad(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)

	id, err := st.CreateProtection(ctx, repoID, "main", true, false, false)
	if err != nil {
		t.Fatalf("CreateProtection: %v", err)
	}
	// New fields default to zero values.
	ps, _ := st.ListProtections(ctx, repoID)
	if len(ps) != 1 || ps[0].RequiredApprovals != 0 || ps[0].RequireCodeownerReview {
		t.Errorf("defaults wrong: %+v", ps)
	}

	// UpdateProtectionRules persists the new fields.
	if err := st.UpdateProtectionRules(ctx, id, repoID, ProtectionRules{
		RequiredApprovals:      2,
		DismissStaleOnPush:     true,
		RequireCodeownerReview: true,
		RequireThreadsResolved: true,
	}); err != nil {
		t.Fatalf("UpdateProtectionRules: %v", err)
	}
	ps, _ = st.ListProtections(ctx, repoID)
	p := ps[0]
	if p.RequiredApprovals != 2 || !p.DismissStaleOnPush || !p.RequireCodeownerReview || !p.RequireThreadsResolved {
		t.Errorf("after Update: %+v", p)
	}
}
