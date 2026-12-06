package ci

import (
	"context"
	"testing"
)

// These tests exercise the CI engine WITHOUT a SQLite store. They're the
// payoff of introducing the PipelineStore interface — what used to require
// `newTestStore(t)` (filesystem, migrations, full DB roundtrip per test)
// now runs in microseconds against an in-memory fake.

// newEngine builds an Engine pinned to the fake store. No worker pool is
// launched — tests probe state machines and contracts, not the goroutine
// runtime. Production wires `Start()` on top.
func newEngine(t *testing.T, fs *fakeStore) *Engine {
	t.Helper()
	e := New(Deps{
		Store:   fs,
		Git:     nil, // tests don't trigger git-touching paths
		WorkDir: t.TempDir(),
		Workers: 1,
	})
	return e
}

// Engine constructs cleanly with the fake. The compile-time check in
// contracts.go covers the interface contract; this confirms the runtime
// path (`New(Deps{Store: fakeStore})`) doesn't panic on a nil git svc
// or similar wiring assumption.
func TestNew_AcceptsFakeStore(t *testing.T) {
	fs := newFakeStore()
	e := newEngine(t, fs)
	if e == nil {
		t.Fatal("New returned nil")
	}
	if e.st == nil {
		t.Fatal("Engine.st not set")
	}
}

// Stats: on a freshly-constructed engine, queue/workers/active are all
// zero. A regression where workers come up pre-busy would surface here.
func TestStats_FreshEngineIsIdle(t *testing.T) {
	fs := newFakeStore()
	e := newEngine(t, fs)
	s := e.Stats()
	if s.QueueDepth != 0 {
		t.Errorf("QueueDepth: want 0, got %d", s.QueueDepth)
	}
	if s.ActiveCancels != 0 {
		t.Errorf("ActiveCancels: want 0, got %d", s.ActiveCancels)
	}
	if s.IssuedTokens != 0 {
		t.Errorf("IssuedTokens: want 0, got %d", s.IssuedTokens)
	}
}

// Cancel on a pipeline the engine has never seen must be a no-op, not a
// panic. This is the defensive path callers rely on — a user clicks
// "Cancel" on a pipeline that's already finished, and the engine should
// shrug, not crash.
func TestCancel_UnknownPipelineIsNoOp(t *testing.T) {
	fs := newFakeStore()
	e := newEngine(t, fs)
	// If Cancel panics, the test fails — recover() would be a false pass.
	e.Cancel(99999)
	e.Cancel(0)
	e.Cancel(-1)
}

// VerifyJobToken: an unknown token must return 0 (not a random non-zero
// job ID). The runner-protocol relies on this to authenticate log/status
// pushes; a regression where any token verifies as some jobID would let
// any runner spoof any job.
func TestVerifyJobToken_UnknownTokenReturnsZero(t *testing.T) {
	fs := newFakeStore()
	e := newEngine(t, fs)
	if got := e.VerifyJobToken("not-a-real-token"); got != 0 {
		t.Errorf("unknown token verified as jobID %d, want 0", got)
	}
	if got := e.VerifyJobToken(""); got != 0 {
		t.Errorf("empty token verified as jobID %d, want 0", got)
	}
}

// --- Store-contract probes ------------------------------------------------
// Sanity tests that the fake correctly models the contract. If these break
// it usually means an engine test elsewhere will misdiagnose a bug as an
// engine fault when really the fake drifted.

func TestFakeStore_PipelineStatusUpdatesAreObservable(t *testing.T) {
	fs := newFakeStore()
	ctx := context.Background()
	p, err := fs.CreatePipeline(ctx, 1, "abc", "main", "wf.yaml", "push")
	if err != nil {
		t.Fatalf("create: %v", err)
	}
	if p.Status != "pending" {
		t.Errorf("freshly created status: want 'pending', got %q", p.Status)
	}
	if err := fs.UpdatePipelineStatus(ctx, p.ID, "running"); err != nil {
		t.Fatalf("update: %v", err)
	}
	got, _ := fs.GetPipeline(ctx, p.ID)
	if got.Status != "running" {
		t.Errorf("after update: want 'running', got %q", got.Status)
	}
}

func TestFakeStore_GetUnknownPipelineErrors(t *testing.T) {
	fs := newFakeStore()
	_, err := fs.GetPipeline(context.Background(), 999)
	if err == nil {
		t.Error("GetPipeline(unknown) returned no error")
	}
}
