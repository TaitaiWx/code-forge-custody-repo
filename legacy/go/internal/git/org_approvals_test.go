package git

import (
	"context"
	"errors"
	"os"
	"testing"
	"time"
)

func TestApprovalAndLocationLocksCoordinateAcrossReplicas(t *testing.T) {
	root := t.TempDir()
	first, second := New(root), New(root)
	tests := []struct {
		name string
		read func(context.Context, int64, bool) (*os.File, error)
		edit func(context.Context, int64, bool) (*os.File, error)
	}{
		{"group policy", first.LockGroupApprovals, second.LockGroupApprovals},
		{"repository location", first.LockRepositoryLocation, second.LockRepositoryLocation},
	}
	for _, tc := range tests {
		t.Run(tc.name, func(t *testing.T) {
			ctx := t.Context()
			reader, err := tc.read(ctx, 1, false)
			if err != nil {
				t.Fatal(err)
			}
			t.Cleanup(func() { _ = reader.Close() })
			peer, err := tc.edit(ctx, 1, false)
			if err != nil {
				t.Fatal(err)
			}
			_ = peer.Close()
			attempt, cancel := context.WithTimeout(ctx, 100*time.Millisecond)
			defer cancel()
			blocked, err := tc.edit(attempt, 1, true)
			if blocked != nil {
				_ = blocked.Close()
			}
			if !errors.Is(err, context.DeadlineExceeded) {
				t.Fatalf("an active publication should block an edit: %v", err)
			}
			other, err := tc.edit(ctx, 2, true)
			if err != nil {
				t.Fatalf("an unrelated scope was blocked: %v", err)
			}
			_ = other.Close()
			_ = reader.Close()
			writer, err := tc.edit(ctx, 1, true)
			if err != nil {
				t.Fatal(err)
			}
			_ = writer.Close()
		})
	}
}
