package store

import (
	"context"
	"errors"
	"fmt"
	"sync"
	"testing"
	"time"
)

func TestPipelineDispatch_AtomicClaimAndExpiredOwner(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	user, err := st.CreateUser(ctx, "worker", "worker@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.CreateRepo(ctx, user, "project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	pid, err := st.CreateQueuedPipeline(ctx, Pipeline{RepoID: repo, CommitSHA: "sha", Ref: "main", Workflow: "ci.yml", Trigger: "push"},
		[]PendingPipelineJob{{Name: "build", Image: "alpine"}})
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now()
	const lease = time.Minute
	const workers = 8
	type claim struct {
		id    int64
		token string
		err   error
	}
	results := make(chan claim, workers)
	var ran sync.WaitGroup
	for i := range workers {
		ran.Go(func() {
			token := fmt.Sprintf("attempt-%d", i)
			id, err := st.ClaimPipelineDispatch(ctx, token, now, lease)
			results <- claim{id: id, token: token, err: err}
		})
	}
	ran.Wait()
	close(results)
	var owner string
	for result := range results {
		if result.err != nil {
			t.Fatal(result.err)
		}
		if result.id == 0 {
			continue
		}
		if result.id != pid || owner != "" {
			t.Fatalf("duplicate or wrong claim %+v after owner %q", result, owner)
		}
		owner = result.token
	}
	if owner == "" {
		t.Fatal("no worker got accepted pipeline")
	}
	if err := st.UpdatePipelineStatus(WithPipelineDispatch(ctx, owner), pid, "running"); err != nil {
		t.Fatal(err)
	}

	id, err := st.ClaimPipelineDispatch(ctx, "recovered", now.Add(lease+time.Second), lease)
	if err != nil || id != pid {
		t.Fatalf("expired claim: id=%d err=%v, expected %d", id, err, pid)
	}
	if ok, err := st.RenewPipelineDispatch(ctx, pid, owner, now.Add(lease+time.Second), lease); err != nil || ok {
		t.Fatalf("superseded owner renewed: ok=%v err=%v", ok, err)
	}
	if err := st.UpdatePipelineStatus(WithPipelineDispatch(ctx, owner), pid, "success"); !errors.Is(err, ErrNotFound) {
		t.Fatalf("superseded pipeline status write: %v", err)
	}

	// A resume event arriving before the previous worker releases its claim
	// stays queued, and a second worker cannot run before the release.
	if err := st.RequestPipelineDispatch(ctx, pid); err != nil {
		t.Fatal(err)
	}
	if id, err := st.ClaimPipelineDispatch(ctx, "blocked", now.Add(lease+2*time.Second), lease); err != nil || id != 0 {
		t.Fatalf("second claim while leased: id=%d err=%v", id, err)
	}
	if err := st.ReleasePipelineDispatch(ctx, pid, "recovered", false); err != nil {
		t.Fatal(err)
	}
	if id, err := st.ClaimPipelineDispatch(ctx, "resumed", now.Add(lease+2*time.Second), lease); err != nil || id != pid {
		t.Fatalf("resume wake lost after release: id=%d err=%v", id, err)
	}
}

func TestScheduledPipeline_CompetingWritersCommitOneRunPerMinute(t *testing.T) {
	st := newTestStore(t)
	ctx := context.Background()
	user, err := st.CreateUser(ctx, "clock", "clock@example.test", "forgedtest1234", false)
	if err != nil {
		t.Fatal(err)
	}
	repo, err := st.CreateRepo(ctx, user, "project", "", true)
	if err != nil {
		t.Fatal(err)
	}
	pipeline := Pipeline{RepoID: repo, CommitSHA: "sha", Ref: "main", Workflow: "nightly.yml", Trigger: "schedule"}
	jobs := []PendingPipelineJob{{Name: "build", Image: "alpine"}}
	minute := time.Date(2026, 12, 5, 12, 0, 0, 0, time.UTC)
	const producers = 8
	results := make(chan error, producers)
	var ran sync.WaitGroup
	for i := range producers {
		ran.Go(func() {
			_, err := st.CreateScheduledPipeline(ctx, pipeline, jobs, minute.Add(time.Duration(i)*time.Second))
			results <- err
		})
	}
	ran.Wait()
	close(results)
	for err := range results {
		if err != nil {
			t.Fatal(err)
		}
	}
	if queued, err := st.PipelineDispatchDepth(ctx); err != nil || queued != 1 {
		t.Fatalf("same minute queued %d workflows, want one; err=%v", queued, err)
	}
	if id, err := st.CreateScheduledPipeline(ctx, pipeline, jobs, minute.Add(time.Minute)); err != nil || id == 0 {
		t.Fatalf("next minute id=%d err=%v", id, err)
	}
}
