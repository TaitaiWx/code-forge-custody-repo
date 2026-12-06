package ci

import (
	"context"
	"fmt"
	"os/exec"
	"sync"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/store"
)

// Round 24 batch 2: more engine UT — `ArtifactDir`, `Subscribe`
// lifecycle, `publishLog`, `closeSubs`, `findExistingDeployment`,
// `asExitError`, `modeName`. Each exercise locks in a contract the
// HTTP / runner / log-streaming code depends on.

// ArtifactDir returns the path the engine writes artifacts under.
// The path must be configurable via Deps.ArtifactDir; if omitted, it
// defaults to <WorkDir>/artifacts.
func TestArtifactDir_RespectsExplicit(t *testing.T) {
	e := New(Deps{
		Store:       newFakeStore(),
		WorkDir:     t.TempDir(),
		Workers:     1,
		ArtifactDir: "/tmp/forged-test-artifacts",
	})
	if got := e.ArtifactDir(); got != "/tmp/forged-test-artifacts" {
		t.Errorf("explicit ArtifactDir: %q", got)
	}
}

func TestArtifactDir_DefaultsUnderWorkDir(t *testing.T) {
	wd := t.TempDir()
	e := New(Deps{Store: newFakeStore(), WorkDir: wd, Workers: 1})
	if got := e.ArtifactDir(); got == "" {
		t.Error("default ArtifactDir empty")
	}
	// Must be under WorkDir.
	if got := e.ArtifactDir(); len(got) < len(wd) || got[:len(wd)] != wd {
		t.Errorf("ArtifactDir not under WorkDir: %q vs %q", got, wd)
	}
}

// ---------------- Subscribe lifecycle ----------------

// Subscribe + publishLog: a single subscriber sees one event.
func TestSubscribe_PublishedEventReachesSubscriber(t *testing.T) {
	e := New(Deps{Store: newFakeStore(), WorkDir: t.TempDir(), Workers: 1})
	ch, cancel := e.Subscribe(42)
	defer cancel()
	e.publishLog(42, LogEvent{Line: "hello"})
	select {
	case ev := <-ch:
		if ev.Line != "hello" {
			t.Errorf("got %q", ev.Line)
		}
	case <-time.After(time.Second):
		t.Error("event never arrived")
	}
}

// Multiple subscribers all see the same event (broadcast).
func TestSubscribe_BroadcastsToAllSubscribers(t *testing.T) {
	e := New(Deps{Store: newFakeStore(), WorkDir: t.TempDir(), Workers: 1})
	ch1, c1 := e.Subscribe(7)
	defer c1()
	ch2, c2 := e.Subscribe(7)
	defer c2()
	e.publishLog(7, LogEvent{Line: "broadcast"})

	for i, ch := range []<-chan LogEvent{ch1, ch2} {
		select {
		case ev := <-ch:
			if ev.Line != "broadcast" {
				t.Errorf("sub %d got %q", i, ev.Line)
			}
		case <-time.After(time.Second):
			t.Errorf("sub %d never received", i)
		}
	}
}

// Cancel removes the subscriber: further events do NOT arrive.
func TestSubscribe_CancelStopsDelivery(t *testing.T) {
	e := New(Deps{Store: newFakeStore(), WorkDir: t.TempDir(), Workers: 1})
	ch, cancel := e.Subscribe(99)
	cancel()
	// Channel is now closed; reads return zero immediately.
	e.publishLog(99, LogEvent{Line: "after cancel"})
	// Give time for any spurious delivery to happen.
	select {
	case _, ok := <-ch:
		if ok {
			t.Error("got event after cancel")
		}
	case <-time.After(50 * time.Millisecond):
		// OK — no delivery is the expected outcome.
	}
}

// publishLog on an unknown jobID is a no-op (the subs map has no entry).
func TestPublishLog_UnknownJobIDNoOp(t *testing.T) {
	e := New(Deps{Store: newFakeStore(), WorkDir: t.TempDir(), Workers: 1})
	// If this panics, the test fails.
	e.publishLog(404, LogEvent{Line: "ghost"})
}

// closeSubs closes every channel and removes the entry. Subsequent
// publishLog must be a no-op.
func TestCloseSubs_ClosesAllAndRemoves(t *testing.T) {
	e := New(Deps{Store: newFakeStore(), WorkDir: t.TempDir(), Workers: 1})
	ch, _ := e.Subscribe(5)
	e.closeSubs(5)
	select {
	case _, ok := <-ch:
		if ok {
			t.Error("channel not closed by closeSubs")
		}
	case <-time.After(time.Second):
		t.Error("ch read timed out — channel should be closed")
	}
	// closeSubs on unknown ID is also a no-op.
	e.closeSubs(99999)
}

// ---------------- findExistingDeployment ----------------

// Returns nil when no deployments exist for the pipeline.
func TestFindExistingDeployment_None(t *testing.T) {
	fs := newFakeStore()
	e := New(Deps{Store: fs, WorkDir: t.TempDir(), Workers: 1})
	got, err := e.findExistingDeployment(context.Background(), 42, 7)
	if got != nil || err != nil {
		t.Errorf("expected nil, got %+v, %v", got, err)
	}
}

// Returns the matching deployment when one exists for (pipelineID, envID).
func TestFindExistingDeployment_Match(t *testing.T) {
	fs := newFakeStore()
	e := New(Deps{Store: fs, WorkDir: t.TempDir(), Workers: 1})
	_, err := fs.CreateDeployment(context.Background(), store.Deployment{
		PipelineID: 42, EnvironmentID: 7, State: "running",
	})
	if err != nil {
		t.Fatal(err)
	}
	got, err := e.findExistingDeployment(context.Background(), 42, 7)
	if got == nil || err != nil {
		t.Fatalf("expected deployment, got %+v, %v", got, err)
	}
	if got.EnvironmentID != 7 {
		t.Errorf("wrong env: %d", got.EnvironmentID)
	}
}

// Returns nil when deployment exists for the pipeline but not the env.
func TestFindExistingDeployment_DifferentEnv(t *testing.T) {
	fs := newFakeStore()
	e := New(Deps{Store: fs, WorkDir: t.TempDir(), Workers: 1})
	_, _ = fs.CreateDeployment(context.Background(), store.Deployment{
		PipelineID: 42, EnvironmentID: 7,
	})
	if got, err := e.findExistingDeployment(context.Background(), 42, 999); got != nil || err != nil {
		t.Errorf("expected nil for different env, got %+v, %v", got, err)
	}
}

// asExitError wrapped-error path: a fmt.Errorf("%w", ...) chain must
// unwrap to the embedded ExitError.
func TestAsExitError_WrappedExitError(t *testing.T) {
	err := exec.Command("/bin/sh", "-c", "exit 5").Run()
	if err == nil {
		t.Skip("exit-5 didn't fail")
	}
	wrapped := fmt.Errorf("step failed: %w", err)
	var ex *exec.ExitError
	if !asExitError(wrapped, &ex) {
		t.Error("wrapped ExitError not detected")
	}
	if ex.ExitCode() != 5 {
		t.Errorf("ExitCode: %d", ex.ExitCode())
	}
}

// ---------------- modeName ----------------

func TestModeName_ExecMode(t *testing.T) {
	e := New(Deps{Store: newFakeStore(), WorkDir: t.TempDir(), Workers: 1, UseDocker: false})
	if got := e.modeName(); got != "exec" {
		t.Errorf("modeName: %q", got)
	}
}

func TestModeName_DockerMode(t *testing.T) {
	// docker daemon may not actually be running; we set useDocker manually
	// after construction since Deps.UseDocker auto-falls-back when daemon
	// isn't reachable.
	e := New(Deps{Store: newFakeStore(), WorkDir: t.TempDir(), Workers: 1})
	e.useDocker = true
	if got := e.modeName(); got != "docker" {
		t.Errorf("modeName: %q", got)
	}
}

// ---------------- Concurrency smoke: many subscribers ----------------

// Stress test: 50 subscribers + 100 publishes. No assertion on individual
// delivery (channels are best-effort); we only care that no panic / no
// data-race occurs (run with `-race`).
func TestSubscribe_HighConcurrencyDoesNotPanic(t *testing.T) {
	e := New(Deps{Store: newFakeStore(), WorkDir: t.TempDir(), Workers: 1})
	const N = 50
	cancels := make([]func(), N)
	for i := 0; i < N; i++ {
		_, cancel := e.Subscribe(1)
		cancels[i] = cancel
	}
	var wg sync.WaitGroup
	for i := 0; i < 100; i++ {
		wg.Add(1)
		go func(i int) {
			defer wg.Done()
			e.publishLog(1, LogEvent{Line: fmt.Sprintf("event %d", i)})
		}(i)
	}
	wg.Wait()
	for _, c := range cancels {
		c()
	}
}
