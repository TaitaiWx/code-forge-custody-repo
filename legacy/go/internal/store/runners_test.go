package store

import (
	"context"
	"errors"
	"strings"
	"testing"
	"time"
)

func TestCreateAndFindRunnerByToken(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()

	r, plain, err := st.CreateRunner(ctx, RunnerScope{}, "build-1", []string{"linux", "x64", "self-hosted"})
	if err != nil {
		t.Fatalf("CreateRunner: %v", err)
	}
	if r.ID == 0 {
		t.Error("expected non-zero id")
	}
	if !strings.HasPrefix(plain, "forged_runner_") {
		t.Errorf("token should be prefixed forged_runner_, got %q", plain)
	}

	got, err := st.FindRunnerByToken(ctx, plain)
	if err != nil {
		t.Fatalf("FindRunnerByToken: %v", err)
	}
	if got.ID != r.ID || got.Name != "build-1" {
		t.Errorf("FindRunnerByToken returned wrong row: %+v", got)
	}
	if len(got.Labels) != 3 {
		t.Errorf("labels = %v, want 3 entries", got.Labels)
	}
}

func TestFindRunnerByToken_RejectsGarbage(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	_, err := st.FindRunnerByToken(context.Background(), "forged_runner_GARBAGE")
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("expected ErrNotFound, got %v", err)
	}
	_, err = st.FindRunnerByToken(context.Background(), "not-a-runner-token")
	if !errors.Is(err, ErrNotFound) {
		t.Errorf("non-prefixed token should also be ErrNotFound, got %v", err)
	}
}

func TestRunnerHeartbeat_OnlineStatus(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	r, _, _ := st.CreateRunner(ctx, RunnerScope{}, "r1", nil)

	if r.IsOnline(RunnerHeartbeatGrace) {
		t.Error("freshly created runner with no heartbeat should be offline")
	}
	if err := st.HeartbeatRunner(ctx, r.ID); err != nil {
		t.Fatalf("HeartbeatRunner: %v", err)
	}
	rs, _ := st.ListRunners(ctx, nil)
	if len(rs) != 1 {
		t.Fatalf("ListRunners count = %d, want 1", len(rs))
	}
	if !rs[0].IsOnline(RunnerHeartbeatGrace) {
		t.Error("after heartbeat, runner should be online")
	}
	// Manually backdate last_seen to test the grace-window cutoff.
	_, _ = st.db.ExecContext(ctx,
		`UPDATE runners SET last_seen = ? WHERE id = ?`,
		time.Now().UTC().Add(-10*time.Minute).Format(time.RFC3339), r.ID)
	rs, _ = st.ListRunners(ctx, nil)
	if rs[0].IsOnline(RunnerHeartbeatGrace) {
		t.Error("backdated runner should be offline")
	}
}

func TestRunnerScopeFilter(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()

	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)
	otherRepoID, _ := st.CreateRepo(ctx, uid, "r2", "", false)

	_, _, _ = st.CreateRunner(ctx, RunnerScope{}, "instance-runner", nil)               // visible to everyone
	_, _, _ = st.CreateRunner(ctx, RunnerScope{RepoID: &repoID}, "r1-runner", nil)      // only repo r
	_, _, _ = st.CreateRunner(ctx, RunnerScope{RepoID: &otherRepoID}, "r2-runner", nil) // only repo r2

	// repoID's view: instance-runner + r1-runner, NOT r2-runner.
	rs, _ := st.ListRunners(ctx, &repoID)
	if len(rs) != 2 {
		t.Fatalf("repo-scope: %d runners, want 2", len(rs))
	}
	for _, r := range rs {
		if r.Name == "r2-runner" {
			t.Errorf("repo r should not see r2-runner")
		}
	}

	// nil scope (admin global view): all 3 visible.
	rs, _ = st.ListRunners(ctx, nil)
	if len(rs) != 3 {
		t.Errorf("global scope: %d runners, want 3", len(rs))
	}
}

func TestCICache_CreateLookupAndLRU(t *testing.T) {
	t.Parallel()
	st := newTestStore(t)
	ctx := context.Background()
	uid, _ := st.CreateUser(ctx, "u", "u@x.com", "password1234", false)
	repoID, _ := st.CreateRepo(ctx, uid, "r", "", false)

	version := CacheVersionHash("linux", "amd64", "go1.26")
	_, err := st.CreateCache(ctx, CIBlobCache{
		RepoID:      repoID,
		CacheKey:    "v1-go-modules",
		VersionHash: version,
		BlobPath:    "ci-cache/1/abc.blob",
		BlobSize:    1024,
		SHA256:      "ab", // exempt from real hashing — store layer is opaque
	})
	if err != nil {
		t.Fatalf("CreateCache: %v", err)
	}

	got, err := st.LookupCache(ctx, repoID, "v1-go-modules", version)
	if err != nil {
		t.Fatalf("LookupCache: %v", err)
	}
	if got == nil || got.BlobSize != 1024 {
		t.Fatalf("LookupCache returned wrong row: %+v", got)
	}

	// LookupCache should bump last_used_at — let's verify.
	first := got.LastUsedAt
	time.Sleep(20 * time.Millisecond)
	got2, _ := st.LookupCache(ctx, repoID, "v1-go-modules", version)
	if !got2.LastUsedAt.After(first) {
		t.Errorf("last_used_at did not advance: first=%v second=%v", first, got2.LastUsedAt)
	}

	// Same key + different version_hash → different cache entries.
	otherVersion := CacheVersionHash("darwin", "arm64", "go1.26")
	if otherVersion == version {
		t.Fatal("CacheVersionHash collision for different os/arch — bug")
	}
	miss, _ := st.LookupCache(ctx, repoID, "v1-go-modules", otherVersion)
	if miss != nil {
		t.Errorf("expected miss for different os/arch, got hit: %+v", miss)
	}

	// SumCacheBytes
	total, _ := st.SumCacheBytes(ctx, repoID)
	if total != 1024 {
		t.Errorf("SumCacheBytes = %d, want 1024", total)
	}

	// ListCacheLRU
	rows, _ := st.ListCacheLRU(ctx, repoID, 10)
	if len(rows) != 1 {
		t.Errorf("ListCacheLRU returned %d rows, want 1", len(rows))
	}
}

func TestCacheVersionHash_Deterministic(t *testing.T) {
	t.Parallel()
	a := CacheVersionHash("linux", "amd64", "v1")
	b := CacheVersionHash("linux", "amd64", "v1")
	if a != b {
		t.Errorf("hash not deterministic: %q vs %q", a, b)
	}
	if CacheVersionHash("linux", "amd64", "v1") == CacheVersionHash("linux", "amd64", "v2") {
		t.Error("different extra should produce different hash")
	}
}
