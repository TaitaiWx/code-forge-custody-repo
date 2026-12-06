package store

import (
	"testing"
	"time"
)

func TestReleaseDeletionsEnqueuePayloads(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := t.Context()
	uid, err := st.CreateUser(ctx, "alice", "alice@example.test", "alicepass1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.CreateRepo(ctx, uid, "release", "", false)
	if err != nil {
		t.Fatal(err)
	}
	for _, tag := range []string{"direct", "cascade"} {
		r, err := st.CreateRelease(ctx, repo, uid, tag, tag, "", false, false)
		if err != nil {
			t.Fatal(err)
		}
		if _, err := st.AddReleaseAsset(ctx, r.ID, tag, "text/plain", tag, 3); err != nil {
			t.Fatal(err)
		}
		if tag == "direct" {
			if err := st.DeleteRelease(ctx, repo, r.ID); err != nil {
				t.Fatal(err)
			}
		}
	}
	if err := st.HardDeleteRepo(ctx, repo); err != nil {
		t.Fatal(err)
	}
	queue, err := st.DueReleaseAssetDeletions(ctx, time.Now())
	if err != nil || len(queue) != 2 || queue[0].StoragePath != "direct" || queue[1].StoragePath != "cascade" {
		t.Fatalf("asset cleanup after release delete and repository purge: %v, %v", queue, err)
	}
}
