package store

import (
	"context"
	"testing"
	"time"
)

// PR + review CRUD. These are the spine of the code-review surface;
// store-layer bugs here corrupt customer collaboration directly:
// numbers go out of order, comments lost, reviewers double-counted,
// labels leak across PRs.

// seedRepoWithUser is a per-test helper that creates one user + one repo
// and returns their IDs.
func seedRepoWithUser(t *testing.T, st *Store) (uid, rid int64) {
	t.Helper()
	ctx := context.Background()
	uid, err := st.CreateUser(ctx, "alice", "a@x", "alicepass1234", false)
	if err != nil {
		t.Fatalf("user: %v", err)
	}
	rid, err = st.CreateRepo(ctx, uid, "r", "", false)
	if err != nil {
		t.Fatalf("repo: %v", err)
	}
	return uid, rid
}

// ---------------- PR create / get / list / state ----------------

func TestCreatePR_NumberStartsAtOne(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	pr, err := st.CreatePR(ctx, rid, uid, "fix", "fixes bug", "feature", "main")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if pr.Number != 1 {
		t.Errorf("first PR number: want 1, got %d", pr.Number)
	}
	if pr.Title != "fix" {
		t.Errorf("title lost: %q", pr.Title)
	}
}

// PRs and issues share the per-repo numbering sequence in the schema —
// but that's the schema's choice, not the store's API. Test the API
// contract: 3 consecutive PR creates increment.
func TestCreatePR_NumberIncrements(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	prev := 0
	for i := 0; i < 3; i++ {
		pr, err := st.CreatePR(ctx, rid, uid, "x", "", "feat", "main")
		if err != nil {
			t.Fatalf("create %d: %v", i, err)
		}
		if pr.Number <= prev {
			t.Errorf("PR %d: number %d not greater than prev %d", i, pr.Number, prev)
		}
		prev = pr.Number
	}
}

func TestGetPR_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	created, _ := st.CreatePR(ctx, rid, uid, "subj", "body", "feat", "main")
	got, err := st.GetPR(ctx, rid, int(created.Number))
	if err != nil {
		t.Fatalf("get: %v", err)
	}
	if got.Title != "subj" || got.SourceBranch != "feat" || got.TargetBranch != "main" {
		t.Errorf("round-trip: %+v", got)
	}
}

func TestListPRs_FiltersByState(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	a, _ := st.CreatePR(ctx, rid, uid, "a", "", "f1", "main")
	b, _ := st.CreatePR(ctx, rid, uid, "b", "", "f2", "main")
	c, _ := st.CreatePR(ctx, rid, uid, "c", "", "f3", "main")
	_ = b
	st.UpdatePRState(ctx, a.ID, "closed", "")
	st.UpdatePRState(ctx, c.ID, "merged", "abcd1234")

	open, _ := st.ListPRs(ctx, rid, "open")
	if len(open) != 1 {
		t.Errorf("open list: want 1, got %d", len(open))
	}
	closed, _ := st.ListPRs(ctx, rid, "closed")
	if len(closed) != 1 {
		t.Errorf("closed list: want 1, got %d", len(closed))
	}
	merged, _ := st.ListPRs(ctx, rid, "merged")
	if len(merged) != 1 {
		t.Errorf("merged list: want 1, got %d", len(merged))
	}
}

func TestCountOpenPRs(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	st.CreatePR(ctx, rid, uid, "a", "", "f1", "main")
	st.CreatePR(ctx, rid, uid, "b", "", "f2", "main")
	merged, _ := st.CreatePR(ctx, rid, uid, "c", "", "f3", "main")
	st.UpdatePRState(ctx, merged.ID, "merged", "sha")

	c, _ := st.CountOpenPRs(ctx, rid)
	if c != 2 {
		t.Errorf("open count: want 2, got %d", c)
	}
}

func TestUpdatePRState_MergeWithSHA(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")
	if err := st.UpdatePRState(ctx, pr.ID, "merged", "deadbeef"); err != nil {
		t.Fatalf("merge: %v", err)
	}
	got, _ := st.GetPR(ctx, rid, int(pr.Number))
	if got.State != "merged" {
		t.Errorf("state: want 'merged', got %q", got.State)
	}
	if got.MergeCommit != "deadbeef" {
		t.Errorf("merge commit lost: %q", got.MergeCommit)
	}
}

func TestFinalizeRecordedMergeKeepsTheFirstReceipt(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := t.Context()
	pr, err := st.CreatePR(ctx, rid, uid, "p", "", "feature", "main")
	if err != nil {
		t.Fatal(err)
	}
	when := time.Now().UTC()
	if won, err := st.FinalizeRecordedMerge(ctx, rid, pr.ID, "first-receipt", "merged-sha", when); err != nil || !won {
		t.Fatalf("initial receipt: won=%v err=%v", won, err)
	}
	if won, err := st.FinalizeRecordedMerge(ctx, rid, pr.ID, "first-receipt", "merged-sha", when.Add(time.Minute)); err != nil || !won {
		t.Fatalf("replayed receipt: won=%v err=%v", won, err)
	}
	if won, err := st.FinalizeRecordedMerge(ctx, rid, pr.ID, "another-receipt", "other-sha", when.Add(time.Minute)); err != nil || won {
		t.Fatalf("competing receipt: won=%v err=%v", won, err)
	}
	if err := st.UpdatePRState(ctx, pr.ID, "closed", ""); err != nil {
		t.Fatal(err)
	}
	got, err := st.GetPRByID(ctx, pr.ID)
	if err != nil || got.State != "merged" || got.MergeCommit != "merged-sha" || got.ClosedAt == nil || !got.ClosedAt.Equal(when) {
		t.Fatalf("recorded merge changed after retry or stale close: %+v %v", got, err)
	}
}

// ---------------- PR comments ----------------

func TestAddAndListPRComments(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")

	c, err := st.AddPRComment(ctx, pr.ID, uid, "first comment")
	if err != nil {
		t.Fatalf("comment: %v", err)
	}
	if c.Body != "first comment" {
		t.Errorf("body lost: %q", c.Body)
	}
	st.AddPRComment(ctx, pr.ID, uid, "second")

	list, err := st.ListPRComments(ctx, pr.ID)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(list) != 2 {
		t.Errorf("want 2 comments, got %d", len(list))
	}
}

// ---------------- Review comments ----------------

func TestAddAndListReviewComments(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")

	rc, err := st.AddReviewComment(ctx, pr.ID, uid, "main.go", 42, "RIGHT", "nit: rename")
	if err != nil {
		t.Fatalf("review comment: %v", err)
	}
	if rc.File != "main.go" || rc.Line != 42 {
		t.Errorf("file/line lost: %+v", rc)
	}

	list, _ := st.ListReviewComments(ctx, pr.ID)
	if len(list) != 1 {
		t.Errorf("review list: want 1, got %d", len(list))
	}
}

// Owner deletion: author can delete their own review comment.
func TestDeleteReviewComment_AuthorCanDelete(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")
	rc, _ := st.AddReviewComment(ctx, pr.ID, uid, "f.go", 1, "RIGHT", "x")

	if err := st.DeleteReviewComment(ctx, pr.ID, rc.ID, uid); err != nil {
		t.Fatalf("delete: %v", err)
	}
	list, _ := st.ListReviewComments(ctx, pr.ID)
	if len(list) != 0 {
		t.Errorf("after delete: %d remain", len(list))
	}
}

// Non-author cannot delete someone else's review comment.
func TestDeleteReviewComment_NonAuthorRefused(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	bobID, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")
	rc, _ := st.AddReviewComment(ctx, pr.ID, uid, "f.go", 1, "RIGHT", "alice's note")

	// Bob tries to delete alice's note — must fail.
	err := st.DeleteReviewComment(ctx, pr.ID, rc.ID, bobID)
	if err == nil {
		// Either the call errors OR it silently no-ops; both acceptable
		// as long as the comment SURVIVES.
		t.Log("DeleteReviewComment returned nil for non-author; checking comment still exists")
	}
	list, _ := st.ListReviewComments(ctx, pr.ID)
	if len(list) != 1 {
		t.Errorf("non-author deleted alice's note: %d comments remain", len(list))
	}
}

// Review-comment range: multi-line review comments.
func TestAddReviewCommentRange(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")

	rc, err := st.AddReviewCommentRange(ctx, pr.ID, uid, "main.go", 10, 15, "RIGHT", "extract this")
	if err != nil {
		t.Fatalf("range: %v", err)
	}
	// Range comment: the start line is recorded; the end is in StartLine/Line
	// fields. The contract that matters: it was added without crash and shows
	// up in the list.
	_ = rc
	list, _ := st.ListReviewComments(ctx, pr.ID)
	if len(list) != 1 {
		t.Errorf("want 1, got %d", len(list))
	}
}

// ---------------- Reviewers ----------------

func TestRequestAndListReviewers(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	bobID, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	carolID, _ := st.CreateUser(ctx, "carol", "c@x", "carolpass1234", false)
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")

	if err := st.RequestReviewer(ctx, pr.ID, bobID); err != nil {
		t.Fatalf("request bob: %v", err)
	}
	if err := st.RequestReviewer(ctx, pr.ID, carolID); err != nil {
		t.Fatalf("request carol: %v", err)
	}

	revs, err := st.ListReviewers(ctx, pr.ID)
	if err != nil {
		t.Fatalf("list: %v", err)
	}
	if len(revs) != 2 {
		t.Errorf("reviewers: want 2, got %d", len(revs))
	}
}

func TestRemoveReviewer_Removes(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	bobID, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")
	st.RequestReviewer(ctx, pr.ID, bobID)

	if err := st.RemoveReviewer(ctx, pr.ID, bobID); err != nil {
		t.Fatalf("remove: %v", err)
	}
	revs, _ := st.ListReviewers(ctx, pr.ID)
	if len(revs) != 0 {
		t.Errorf("after remove: %d reviewers", len(revs))
	}
}

func TestSetReviewerState_FlipsVerdict(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	bobID, _ := st.CreateUser(ctx, "bob", "b@x", "bobpass12345", false)
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")
	st.RequestReviewer(ctx, pr.ID, bobID)

	if err := st.SetReviewerState(ctx, pr.ID, bobID, "approved"); err != nil {
		t.Fatalf("set verdict: %v", err)
	}
	revs, _ := st.ListReviewers(ctx, pr.ID)
	if len(revs) != 1 {
		t.Fatalf("reviewers: %d", len(revs))
	}
	if revs[0].State != "approved" {
		t.Errorf("verdict not persisted: %q", revs[0].State)
	}
}

// ---------------- PR labels ----------------

func TestSetPRLabels_RoundTrip(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	bug, _ := st.CreateLabel(ctx, rid, "bug", "#f00", "")
	feat, _ := st.CreateLabel(ctx, rid, "feature", "#0f0", "")
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")

	if err := st.SetPRLabels(ctx, pr.ID, []int64{bug, feat}); err != nil {
		t.Fatalf("set labels: %v", err)
	}
	labels, _ := st.PRLabels(ctx, pr.ID)
	if len(labels) != 2 {
		t.Errorf("want 2 labels, got %d", len(labels))
	}
}

// Replace: SetPRLabels with a different list should atomically swap.
func TestSetPRLabels_Replace(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	bug, _ := st.CreateLabel(ctx, rid, "bug", "#f00", "")
	feat, _ := st.CreateLabel(ctx, rid, "feature", "#0f0", "")
	wontfix, _ := st.CreateLabel(ctx, rid, "wontfix", "#888", "")
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")

	st.SetPRLabels(ctx, pr.ID, []int64{bug, feat})
	st.SetPRLabels(ctx, pr.ID, []int64{wontfix}) // replace
	labels, _ := st.PRLabels(ctx, pr.ID)
	if len(labels) != 1 || labels[0].ID != wontfix {
		t.Errorf("replace failed: %+v", labels)
	}
}

// Clearing labels: SetPRLabels(nil) drops everything.
func TestSetPRLabels_ClearWithEmpty(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	uid, rid := seedRepoWithUser(t, st)
	ctx := context.Background()
	bug, _ := st.CreateLabel(ctx, rid, "bug", "#f00", "")
	pr, _ := st.CreatePR(ctx, rid, uid, "p", "", "f", "main")
	st.SetPRLabels(ctx, pr.ID, []int64{bug})
	st.SetPRLabels(ctx, pr.ID, nil)
	labels, _ := st.PRLabels(ctx, pr.ID)
	if len(labels) != 0 {
		t.Errorf("clear failed: %d labels remain", len(labels))
	}
}
