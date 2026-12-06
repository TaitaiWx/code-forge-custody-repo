package registry

import (
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"golang.org/x/sys/unix"
)

func TestPruneStaleUploadsRemovesOnlyAbandonedBlobStages(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	now := time.Now()
	old := now.Add(-2 * uploadLifetime)
	stages := filepath.Join(bs.Root(), "uploads")
	for name, stamp := range map[string]time.Time{"blob-stale": old, "blob-active": old, "blob-fresh": now} {
		path := filepath.Join(stages, name)
		if err := os.WriteFile(path, []byte("payload"), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := os.Chtimes(path, stamp, stamp); err != nil {
			t.Fatal(err)
		}
	}
	active, err := os.OpenFile(filepath.Join(stages, "blob-active"), os.O_RDWR, 0)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = active.Close() })
	if err := unix.Flock(int(active.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		t.Fatal(err)
	}
	if err := bs.PruneStaleUploads(t.Context(), now); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(stages, "blob-stale")); !os.IsNotExist(err) {
		t.Errorf("abandoned stage still on disk: %v", err)
	}
	for _, kept := range []string{"blob-active", "blob-fresh"} {
		if _, err := os.Stat(filepath.Join(stages, kept)); err != nil {
			t.Errorf("stage %s was not kept: %v", kept, err)
		}
	}
}

func TestPruneStaleUploadsKeepsActiveAndLockedStages(t *testing.T) {
	bs, db := newTestBlobStore(t)
	ctx := t.Context()
	uid, err := db.CreateUser(ctx, "alice", "alice@example.test", "alicepass1234", false)
	if err != nil {
		t.Fatal(err)
	}
	active, err := db.StartUpload(ctx, "docker", uid, 0)
	if err != nil {
		t.Fatal(err)
	}
	expired, err := db.StartUpload(ctx, "docker", uid, 0)
	if err != nil {
		t.Fatal(err)
	}
	now := time.Now().UTC()
	old := now.Add(-2 * uploadLifetime)
	if _, err := db.DB().ExecContext(ctx, `UPDATE package_uploads SET started_at = ? WHERE uuid = ?`, old.Format(time.RFC3339Nano), expired); err != nil {
		t.Fatal(err)
	}
	orphan, locked := strings.Repeat("a", 32), strings.Repeat("b", 32)
	for _, id := range []string{active, expired, orphan, locked} {
		path := bs.UploadPath(id)
		if err := os.WriteFile(path, []byte("chunk"), 0o600); err != nil {
			t.Fatal(err)
		}
		if err := os.Chtimes(path, old, old); err != nil {
			t.Fatal(err)
		}
	}
	f, err := bs.lockUpload(locked, false)
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() { _ = f.Close() })
	if err := bs.PruneStaleUploads(ctx, now); err != nil {
		t.Fatal(err)
	}
	for _, id := range []string{active, locked} {
		if _, err := os.Stat(bs.UploadPath(id)); err != nil {
			t.Fatalf("stage %s should be kept: %v", id, err)
		}
	}
	for _, id := range []string{expired, orphan} {
		if _, err := os.Stat(bs.UploadPath(id)); !os.IsNotExist(err) {
			t.Fatalf("stage %s should be deleted: %v", id, err)
		}
	}
	if exists, err := db.PackageUploadExists(ctx, expired); err != nil || exists {
		t.Fatalf("expired session was not removed: exists=%v err=%v", exists, err)
	}
}
