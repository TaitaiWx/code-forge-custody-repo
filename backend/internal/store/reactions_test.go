package store

import (
	"context"
	"testing"
)

func TestReactionsCRUDAndAggregation(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	alice, _ := st.CreateUser(ctx, "alice", "a@x.com", "password1234", false)
	bob, _ := st.CreateUser(ctx, "bob", "b@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, alice, "r", "", false)
	pr, _ := st.CreatePR(ctx, repoID, alice, "first", "", "feat", "main")
	c, _ := st.AddPRComment(ctx, pr.ID, alice, "hi")

	// Both react with 👍, alice also adds 🎉
	added, _ := st.AddReaction(ctx, ReactionPRComment, c.ID, alice, "+1")
	if !added {
		t.Error("first add should be inserted")
	}
	added, _ = st.AddReaction(ctx, ReactionPRComment, c.ID, alice, "+1")
	if added {
		t.Error("duplicate add should be no-op")
	}
	_, _ = st.AddReaction(ctx, ReactionPRComment, c.ID, bob, "+1")
	_, _ = st.AddReaction(ctx, ReactionPRComment, c.ID, alice, "tada")

	// Aggregation from alice's perspective: +1 should be count=2 mine=true; tada count=1 mine=true.
	summaries, err := st.ListReactions(ctx, ReactionPRComment, c.ID, alice)
	if err != nil {
		t.Fatal(err)
	}
	got := map[string]ReactionSummary{}
	for _, s := range summaries {
		got[s.Emoji] = s
	}
	if got["+1"].Count != 2 || !got["+1"].Mine {
		t.Errorf("+1: %+v", got["+1"])
	}
	if got["tada"].Count != 1 || !got["tada"].Mine {
		t.Errorf("tada: %+v", got["tada"])
	}

	// Bob's perspective: +1 mine=true, tada mine=false.
	summaries, _ = st.ListReactions(ctx, ReactionPRComment, c.ID, bob)
	for _, s := range summaries {
		if s.Emoji == "+1" && !s.Mine {
			t.Error("bob should own +1")
		}
		if s.Emoji == "tada" && s.Mine {
			t.Error("bob should NOT own tada")
		}
	}

	// Remove alice's +1 → count drops to 1.
	_ = st.RemoveReaction(ctx, ReactionPRComment, c.ID, alice, "+1")
	summaries, _ = st.ListReactions(ctx, ReactionPRComment, c.ID, alice)
	for _, s := range summaries {
		if s.Emoji == "+1" {
			if s.Count != 1 {
				t.Errorf("after remove: want count 1 got %d", s.Count)
			}
			if s.Mine {
				t.Error("alice should no longer own +1")
			}
		}
	}
}

func TestReactionsRejectsBadEmoji(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "r", "", false)
	pr, _ := st.CreatePR(ctx, rid, uid, "x", "", "f", "main")
	c, _ := st.AddPRComment(ctx, pr.ID, uid, "hi")
	if _, err := st.AddReaction(ctx, ReactionPRComment, c.ID, uid, "rocketship"); err == nil {
		t.Error("should reject unsupported emoji")
	}
}

func TestImportsLifecycle(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	rid, _ := st.CreateRepo(ctx, uid, "imported", "", false)
	id, err := st.CreateImport(ctx, uid, "https://github.com/foo/bar.git")
	if err != nil {
		t.Fatal(err)
	}
	im, _ := st.GetImport(ctx, id)
	if im.Status != "pending" {
		t.Errorf("status: %s", im.Status)
	}
	if err := st.UpdateImport(ctx, id, "success", "", &rid); err != nil {
		t.Fatalf("update: %v", err)
	}
	im, _ = st.GetImport(ctx, id)
	if im.Status != "success" || im.TargetRepo == nil || *im.TargetRepo != rid || im.FinishedAt == nil {
		t.Errorf("after success: %+v", im)
	}
}

func TestDiscoverPublicRepos(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	pubID, _ := st.CreateRepo(ctx, uid, "popular", "stars galore", false)
	privID, _ := st.CreateRepo(ctx, uid, "secret", "private", true)
	_, _ = st.CreateRepo(ctx, uid, "fresh", "no stars", false)

	// Star the popular one twice (need 2 different users).
	other, _ := st.CreateUser(ctx, "o", "o@x.com", "password1234", false)
	_ = st.Star(ctx, uid, pubID)
	_ = st.Star(ctx, other, pubID)

	// Sort by stars: popular comes first.
	hits, err := st.DiscoverPublicRepos(ctx, "stars", 10)
	if err != nil {
		t.Fatal(err)
	}
	if len(hits) < 2 {
		t.Fatalf("want >=2 public repos, got %d", len(hits))
	}
	if hits[0].Repo.Name != "popular" || hits[0].StarCount != 2 {
		t.Errorf("first hit: %+v stars=%d", hits[0].Repo.Name, hits[0].StarCount)
	}
	// Verify private repo NOT included.
	for _, h := range hits {
		if h.Repo.ID == privID {
			t.Errorf("private repo leaked into discover: %+v", h.Repo)
		}
	}
}
