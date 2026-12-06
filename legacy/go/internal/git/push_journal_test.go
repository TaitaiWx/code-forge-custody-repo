package git

import (
	"context"
	"errors"
	"fmt"
	"os"
	"path/filepath"
	"slices"
	"strings"
	"testing"
	"time"
)

func TestPushJournalRetriesAndPrunesAbandonedTemporaryFiles(t *testing.T) {
	journal, err := NewPushJournal(t.TempDir(), "")
	if err != nil {
		t.Fatal(err)
	}
	input := strings.Repeat("0", 40) + " " + strings.Repeat("a", 40) + " refs/heads/main\n"
	if err := RecordReceivedPush(journal.dir, 7, "alice", strings.NewReader(input)); err != nil {
		t.Fatal(err)
	}
	oldTemp := filepath.Join(journal.dir, pendingPushPrefix+"fixture")
	if err := os.WriteFile(oldTemp, []byte("interrupted"), 0o600); err != nil {
		t.Fatal(err)
	}
	old := time.Now().Add(-48 * time.Hour)
	if err := os.Chtimes(oldTemp, old, old); err != nil {
		t.Fatal(err)
	}
	notReady := errors.New("database unavailable")
	var eventID string
	err = journal.Drain(t.Context(), func(_ context.Context, event ReceivedPush) error {
		eventID = event.ID
		return notReady
	}, nil)
	if !errors.Is(err, notReady) || eventID == "" {
		t.Fatalf("first dispatch = %v, event=%q", err, eventID)
	}
	if _, err := os.Stat(oldTemp); !errors.Is(err, os.ErrNotExist) {
		t.Fatalf("old temporary file was not removed: %v", err)
	}
	attempts := 0
	if err := journal.Drain(t.Context(), func(_ context.Context, event ReceivedPush) error {
		attempts++
		if event.ID != eventID || event.RepoID != 7 || len(event.Updates) != 1 || event.Updates[0].Name != "refs/heads/main" {
			t.Fatalf("unexpected replay: %+v", event)
		}
		return nil
	}, nil); err != nil || attempts != 1 {
		t.Fatalf("retry: attempts=%d err=%v", attempts, err)
	}
	if entries, err := os.ReadDir(journal.dir); len(entries) != 0 || err != nil {
		t.Fatalf("completed push left a record: %v %v", entries, err)
	}
}

func TestPrepareReconcilesPreviousPushBeforeMovingSameRefAgain(t *testing.T) {
	root := t.TempDir()
	svc := New(root)
	if err := svc.Init("alice", "project", "main"); err != nil {
		t.Fatal(err)
	}
	before, err := svc.InitFirstCommit("alice", "project", "main", "old.txt", "a", "Alice", "alice@example.test", "initial")
	if err != nil {
		t.Fatal(err)
	}
	after, err := svc.FileEdit("alice", "project", "main", "new.txt", "b", "Alice", "alice@example.test", "next commit")
	if err != nil {
		t.Fatal(err)
	}
	const ref = "refs/heads/main"
	path := svc.Path("alice", "project")
	if err := writeRepositoryRef(t.Context(), path, RefUpdate{Name: ref, Before: after, After: before}, "", nil); err != nil {
		t.Fatal(err)
	}
	journal, err := NewPushJournal(root, "")
	if err != nil {
		t.Fatal(err)
	}
	t.Chdir(path)
	first := RefUpdate{Name: ref, Before: before, After: after}
	second := RefUpdate{Name: ref, Before: after, After: before}
	call := func(phase, id string, update RefUpdate) {
		t.Helper()
		input := strings.NewReader(fmt.Sprintf("%s %s %s\n", update.Before, update.After, update.Name))
		if err := RecordRefTransaction(journal.dir, phase, id, 7, "alice", input); err != nil {
			t.Fatal(err)
		}
	}
	call("prepared", "interrupted", first)
	if err := writeRepositoryRef(t.Context(), path, first, "", nil); err != nil {
		t.Fatal(err)
	}
	// The first Git process stopped before its committed callback. A second
	// writer prepares a rewind before the journal worker has a chance to run.
	call("prepared", "rewind", second)
	if err := writeRepositoryRef(t.Context(), path, second, "", nil); err != nil {
		t.Fatal(err)
	}
	call("committed", "rewind", second)
	var delivered []RefUpdate
	if err := journal.Drain(t.Context(), func(_ context.Context, event ReceivedPush) error {
		delivered = append(delivered, event.Updates...)
		return nil
	}, nil); err != nil {
		t.Fatal(err)
	}
	if len(delivered) != 2 || !slices.Contains(delivered, first) || !slices.Contains(delivered, second) {
		t.Fatalf("expected both updates, got %+v", delivered)
	}
}
