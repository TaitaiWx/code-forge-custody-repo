package git

import (
	"context"
	"errors"
	"testing"
	"time"
)

func TestPublisherRejectsStaleBranchWithoutAReceipt(t *testing.T) {
	root := t.TempDir()
	svc := New(root)
	if err := svc.Init("alice", "project", "main"); err != nil {
		t.Fatal(err)
	}
	old, err := svc.InitFirstCommit("alice", "project", "main", "old.txt", "a", "Alice", "alice@example.test", "initial")
	if err != nil {
		t.Fatal(err)
	}
	tip, err := svc.FileEdit("alice", "project", "main", "new.txt", "b", "Alice", "alice@example.test", "concurrent edit")
	if err != nil {
		t.Fatal(err)
	}
	journal, err := NewPushJournal(root, "")
	if err != nil {
		t.Fatal(err)
	}
	publish, id := journal.Publisher(t.Context(), 7, "alice", nil)
	update := RefUpdate{Name: "refs/heads/main", Before: old, After: tip}
	if err := publish(svc.Path("alice", "project"), update); !errors.Is(err, ErrRefChanged) {
		t.Fatalf("publish after another update = %v, expected a stale branch error", err)
	}
	current, err := svc.BranchCommit("alice", "project", "main")
	if err != nil || current != tip {
		t.Fatalf("existing branch update was overwritten, tip=%s err=%v", current, err)
	}
	seen := false
	if err := journal.Drain(t.Context(), func(_ context.Context, event ReceivedPush) error {
		seen = true
		if event.ID != id || !event.Prepared {
			t.Fatalf("unexpected journal entry: %+v", event)
		}
		if err := svc.ConfirmPublishedRef("alice", "project", event); !errors.Is(err, ErrRefNotPublished) {
			t.Fatalf("stale branch update has a receipt: %v", err)
		}
		return ErrRefNotPublished
	}, nil); err != nil {
		t.Fatal(err)
	}
	if !seen {
		t.Fatal("expected the prepared update to be checked for a receipt")
	}
}

func TestMergeQueuePublicationVerifiesSourceAndTargetTogether(t *testing.T) {
	svc := New(t.TempDir())
	const owner, repo = "alice", "project"
	if err := svc.Init(owner, repo, "main"); err != nil {
		t.Fatal(err)
	}
	base, err := svc.InitFirstCommit(owner, repo, "main", "base.txt", "base", "Alice", "alice@example.test", "base")
	if err != nil {
		t.Fatal(err)
	}
	ctx := t.Context()
	if out, err := queueGit(ctx, svc.Path(owner, repo), "update-ref", "refs/heads/feature", base).CombinedOutput(); err != nil {
		t.Fatalf("create source: %v (%s)", err, out)
	}
	edit := func(file string) string {
		t.Helper()
		sha, err := svc.FileEdit(owner, repo, "feature", file, file, "Alice", "alice@example.test", file)
		if err != nil {
			t.Fatal(err)
		}
		return sha
	}
	head := edit("head.txt")
	candidate, err := svc.PrepareMergeCandidate(ctx, owner, repo, base, head, "Alice", "alice@example.test", "merge", time.Now())
	if err != nil {
		t.Fatal(err)
	}
	edit("another.txt")
	if err := svc.PublishMergeCandidate(ctx, owner, repo, "feature", "main", head, base, candidate, nil, nil); !errors.Is(err, ErrRefChanged) {
		t.Fatalf("expected a stale source error, got %v", err)
	}
	if tip, err := svc.BranchCommit(owner, repo, "main"); err != nil || tip != base {
		t.Fatalf("target advanced on a stale source: %s %v", tip, err)
	}
}

func TestForkBranchVerificationLocksTheSourceUntilPublicationReturns(t *testing.T) {
	svc := New(t.TempDir())
	const owner, repo = "contributor", "fork"
	if err := svc.Init(owner, repo, "main"); err != nil {
		t.Fatal(err)
	}
	base, err := svc.InitFirstCommit(owner, repo, "main", "README.md", "base", "Fixture", "fixture@example.test", "Base")
	if err != nil {
		t.Fatal(err)
	}
	tip, err := svc.FileEdit(owner, repo, "main", "README.md", "tip", "Fixture", "fixture@example.test", "Edit")
	if err != nil {
		t.Fatal(err)
	}
	ctx := t.Context()
	verify := verifiedBranch{path: svc.Path(owner, repo), ref: "refs/heads/main", sha: tip}
	update := func() error {
		return queueGit(ctx, verify.path, "update-ref", verify.ref.String(), base, tip).Run()
	}
	publicationCtx, cancel := context.WithCancel(ctx)
	defer cancel()
	if err := verify.withLock(publicationCtx, func() error {
		cancel()
		if err := update(); err == nil {
			t.Error("another writer updated a prepared source branch")
		}
		return nil
	}); err != nil {
		t.Fatal(err)
	}
	if err := update(); err != nil {
		t.Fatalf("the verify-only transaction did not release the branch: %v", err)
	}
	if err := verify.withLock(ctx, func() error {
		t.Error("publication ran on an outdated source branch")
		return nil
	}); !errors.Is(err, ErrRefChanged) {
		t.Fatalf("stale source verification = %v, want ErrRefChanged", err)
	}
}

func TestCheckedMergeAcceptsLongForkSourceRef(t *testing.T) {
	svc := New(t.TempDir())
	const owner, repo = "alice", "fork-approval"
	if err := svc.Init(owner, repo, "main"); err != nil {
		t.Fatal(err)
	}
	base, err := svc.InitFirstCommit(owner, repo, "main", "base.txt", "base", "Alice", "alice@example.test", "base")
	if err != nil {
		t.Fatal(err)
	}
	ctx := t.Context()
	update := func(ref, value string) {
		t.Helper()
		if out, err := queueGit(ctx, svc.Path(owner, repo), "update-ref", ref, value).CombinedOutput(); err != nil {
			t.Fatalf("write fixture ref: %v (%s)", err, out)
		}
	}
	update("refs/heads/feature", base)
	head, err := svc.FileEdit(owner, repo, "feature", "head.txt", "content", "Alice", "alice@example.test", "change")
	if err != nil {
		t.Fatal(err)
	}
	const forkRef = "refs/forks/another-contributor/fork-approval/feature"
	update(forkRef, head)
	got, err := svc.MergeChecked(owner, repo, forkRef, "main", MergeFFOnly, "", "", "",
		func(target, source, proposed string) error {
			if target != base || source != head || proposed != head {
				t.Fatalf("incorrect reviewed merge inputs: %s %s %s", target, source, proposed)
			}
			return nil
		})
	if err != nil || got != head {
		t.Fatalf("fork merge = %s (%v), want %s", got, err, head)
	}
}
