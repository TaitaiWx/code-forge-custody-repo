package store

import (
	"context"
	"errors"
	"testing"
)

func setupPRForAutoMerge(t *testing.T) (*Store, context.Context, int64, int64) {
	t.Helper()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	pr, err := st.CreatePR(ctx, repoID, uid, "fix", "", "feat", "main")
	if err != nil {
		t.Fatalf("CreatePR: %v", err)
	}
	return st, ctx, pr.ID, uid
}

func TestEnableAutoMerge_RoundTrip(t *testing.T) {
	t.Parallel()
	st, ctx, prID, uid := setupPRForAutoMerge(t)

	if err := st.EnableAutoMerge(ctx, prID, AutoMergeArm{
		PRID: prID, Style: "squash", ByUserID: uid,
		Title: "feat: x", Body: "details", HeadSHA: "abc123",
	}); err != nil {
		t.Fatalf("EnableAutoMerge: %v", err)
	}

	arm, err := st.GetAutoMergeArm(ctx, prID)
	if err != nil {
		t.Fatalf("GetAutoMergeArm: %v", err)
	}
	if arm == nil {
		t.Fatal("expected armed, got nil")
	}
	if arm.Style != "squash" || arm.ByUserID != uid || arm.Title != "feat: x" || arm.Body != "details" || arm.HeadSHA != "abc123" {
		t.Errorf("arm round-trip mismatch: %+v", arm)
	}
}

func TestEnableAutoMerge_InvalidStyleRejected(t *testing.T) {
	t.Parallel()
	st, ctx, prID, uid := setupPRForAutoMerge(t)
	if err := st.EnableAutoMerge(ctx, prID, AutoMergeArm{PRID: prID, Style: "weird", ByUserID: uid}); err == nil {
		t.Error("expected error for invalid style")
	}
}

func TestEnableAutoMerge_OnlyOpenPRs(t *testing.T) {
	t.Parallel()
	st, ctx, prID, uid := setupPRForAutoMerge(t)
	// Close the PR first.
	if err := st.UpdatePRState(ctx, prID, "closed", ""); err != nil {
		t.Fatalf("UpdatePRState: %v", err)
	}
	err := st.EnableAutoMerge(ctx, prID, AutoMergeArm{PRID: prID, Style: "ff", ByUserID: uid})
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("expected ErrNotFound on closed PR, got %v", err)
	}
}

func TestGetAutoMergeArm_NotArmedReturnsNilNil(t *testing.T) {
	t.Parallel()
	st, ctx, prID, _ := setupPRForAutoMerge(t)
	arm, err := st.GetAutoMergeArm(ctx, prID)
	if err != nil {
		t.Errorf("GetAutoMergeArm on un-armed PR returned error: %v", err)
	}
	if arm != nil {
		t.Errorf("expected nil arm, got %+v", arm)
	}
}

func TestDisableAutoMerge_ClearsAllFields(t *testing.T) {
	t.Parallel()
	st, ctx, prID, uid := setupPRForAutoMerge(t)
	_ = st.EnableAutoMerge(ctx, prID, AutoMergeArm{PRID: prID, Style: "ff", ByUserID: uid, HeadSHA: "x"})
	if err := st.DisableAutoMerge(ctx, prID); err != nil {
		t.Fatalf("DisableAutoMerge: %v", err)
	}
	arm, _ := st.GetAutoMergeArm(ctx, prID)
	if arm != nil {
		t.Errorf("after disable, expected nil arm, got %+v", arm)
	}
}

func TestListArmedPRsForBranch_OnlyOpenArmedMatchingBranch(t *testing.T) {
	t.Parallel()
	st, ctx, _, _ := setupPRForAutoMerge(t)
	uid, _ := st.CreateUser(ctx, "bob", "b@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r2", "", false)

	// Three PRs on r2:
	//   #1 source=feat-a, armed   → match
	//   #2 source=feat-b, armed   → not match (different branch)
	//   #3 source=feat-a, NOT armed → not match (not armed)
	pr1, _ := st.CreatePR(ctx, repoID, uid, "1", "", "feat-a", "main")
	pr2, _ := st.CreatePR(ctx, repoID, uid, "2", "", "feat-b", "main")
	_, _ = st.CreatePR(ctx, repoID, uid, "3", "", "feat-a", "main")
	_ = st.EnableAutoMerge(ctx, pr1.ID, AutoMergeArm{PRID: pr1.ID, Style: "ff", ByUserID: uid})
	_ = st.EnableAutoMerge(ctx, pr2.ID, AutoMergeArm{PRID: pr2.ID, Style: "ff", ByUserID: uid})

	got, err := st.ListArmedPRsForBranch(ctx, repoID, "feat-a")
	if err != nil {
		t.Fatalf("ListArmedPRsForBranch: %v", err)
	}
	if len(got) != 1 {
		t.Fatalf("expected 1 armed PR on feat-a, got %d", len(got))
	}
	if got[0].ID != pr1.ID {
		t.Errorf("wrong PR returned: %+v", got[0])
	}
}

func TestListArmedPRsForBranch_SkipsClosedPRs(t *testing.T) {
	t.Parallel()
	st, ctx, prID, uid := setupPRForAutoMerge(t)
	_ = st.EnableAutoMerge(ctx, prID, AutoMergeArm{PRID: prID, Style: "ff", ByUserID: uid})

	// Close the PR. arm row stays in DB but state is no longer 'open'.
	_ = st.UpdatePRState(ctx, prID, "closed", "")
	got, _ := st.ListArmedPRsForBranch(ctx, 1, "feat") // any repo / any branch
	for _, p := range got {
		if p.ID == prID {
			t.Error("ListArmedPRsForBranch returned a closed PR — auto-merge would race the close")
		}
	}
}
