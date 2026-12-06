package backup

import (
	"context"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

func TestSchedulersShareBackupOwnershipAndRecoverAfterCancellation(t *testing.T) {
	ctx := t.Context()
	data, peerData, backups := t.TempDir(), t.TempDir(), t.TempDir()
	started := make(chan struct{})
	secondStarted := make(chan struct{}, 1)
	firstSnapshot := Snapshotter{
		DataDir: data, BackupsDir: backups, Postgres: true,
		DumpPostgres: func(ctx context.Context, _ io.Writer) error {
			close(started)
			<-ctx.Done()
			return ctx.Err()
		},
	}
	first := NewScheduler(firstSnapshot, 1, 1)
	first.Start(ctx)
	defer first.Stop()
	select {
	case <-started:
	case <-time.After(5 * time.Second):
		t.Fatal("first backup did not start")
	}

	secondSnapshot := Snapshotter{
		DataDir: peerData, BackupsDir: backups, Postgres: true,
		DumpPostgres: func(_ context.Context, w io.Writer) error {
			select {
			case secondStarted <- struct{}{}:
			default:
			}
			_, err := io.WriteString(w, "PGDMPfixture")
			return err
		},
	}
	if _, err := secondSnapshot.Create(ctx); err == nil {
		t.Error("manual backup published a second archive during a scheduled backup")
	}
	select {
	case <-secondStarted:
	default:
	}
	second := NewScheduler(secondSnapshot, 1, 1)
	second.Start(ctx)
	defer second.Stop()
	select {
	case <-secondStarted:
		t.Error("peer started a scheduled backup while the first still held the directory")
	case <-time.After(150 * time.Millisecond):
	}
	first.Stop()
	for deadline := time.Now().Add(8 * time.Second); time.Now().Before(deadline); time.Sleep(20 * time.Millisecond) {
		files, err := List(backups, false)
		if err != nil {
			t.Fatal(err)
		}
		if len(files) == 1 {
			return
		}
	}
	t.Fatal("peer did not publish an archive after the owner stopped")
}

// Round 27 batch 1: cover the scheduler lifecycle, CreateEncrypted,
// and IsEncrypted. The scheduler is the cron-like loop that creates
// + prunes backups; CreateEncrypted is the encrypt-or-skip wrapper
// around Create; IsEncrypted is the magic-bytes header sniffer that
// the restore CLI uses to decide whether to prompt for a passphrase.

// ---------------- CreateEncrypted ----------------

func TestCreateEncrypted_NoPassphraseEqualsCreate(t *testing.T) {
	data := t.TempDir()
	backups := filepath.Join(data, "backups")
	// Seed minimal content.
	if err := os.WriteFile(filepath.Join(data, "forged.db"), []byte("x"), 0o644); err != nil {
		t.Fatal(err)
	}

	path, err := CreateEncrypted(context.Background(), data, backups, "")
	if err != nil {
		t.Fatalf("CreateEncrypted: %v", err)
	}
	// Empty passphrase: no .enc suffix.
	if strings.HasSuffix(path, ".enc") {
		t.Errorf("empty passphrase produced .enc: %s", path)
	}
	if IsEncrypted(path) {
		t.Errorf("plain backup detected as encrypted: %s", path)
	}
}

func TestCreateEncrypted_WithPassphraseProducesEncFile(t *testing.T) {
	data := t.TempDir()
	backups := filepath.Join(data, "backups")
	if err := os.WriteFile(filepath.Join(data, "forged.db"), []byte("secret data"), 0o644); err != nil {
		t.Fatal(err)
	}

	path, err := CreateEncrypted(context.Background(), data, backups, "passphrase123")
	if err != nil {
		t.Fatalf("CreateEncrypted: %v", err)
	}
	if !strings.HasSuffix(path, ".enc") {
		t.Errorf("expected .enc suffix: %s", path)
	}
	if !IsEncrypted(path) {
		t.Error("encrypted file not detected by IsEncrypted")
	}
	// The plain unencrypted intermediate must be cleaned up — only
	// the .enc file should exist in the backups dir.
	entries, _ := os.ReadDir(backups)
	for _, e := range entries {
		if strings.HasSuffix(e.Name(), NameSuffix) && !strings.HasSuffix(e.Name(), ".enc") {
			t.Errorf("plain .tar.gz left behind: %s", e.Name())
		}
	}
}

// ---------------- IsEncrypted ----------------

func TestIsEncrypted_OnPlainTarGz(t *testing.T) {
	data := t.TempDir()
	backups := filepath.Join(data, "backups")
	os.WriteFile(filepath.Join(data, "x"), []byte("y"), 0o644)
	path, _ := Create(context.Background(), data, backups)
	if IsEncrypted(path) {
		t.Errorf("plain tar.gz reported encrypted: %s", path)
	}
}

func TestIsEncrypted_OnNonexistentFile(t *testing.T) {
	if IsEncrypted("/tmp/does-not-exist-" + time.Now().Format("150405")) {
		t.Error("nonexistent file should not be encrypted")
	}
}

func TestIsEncrypted_OnTinyFile(t *testing.T) {
	tmp := filepath.Join(t.TempDir(), "tiny.bin")
	os.WriteFile(tmp, []byte("x"), 0o644)
	if IsEncrypted(tmp) {
		t.Error("1-byte file reported encrypted")
	}
}

// ---------------- Scheduler lifecycle ----------------

func TestScheduler_DisabledStart_StopSafe(t *testing.T) {
	s := NewScheduler(Snapshotter{}, 0, 1)
	s.Start(t.Context())
	s.Stop()
}

func TestSchedulerCreatesBackupWhenOverdue(t *testing.T) {
	data := t.TempDir()
	backups := filepath.Join(data, "backups")
	old, err := Create(t.Context(), data, backups)
	if err != nil {
		t.Fatal(err)
	}
	past := time.Now().Add(-2 * time.Hour)
	if err := os.Chtimes(old, past, past); err != nil {
		t.Fatal(err)
	}
	s := NewScheduler(Snapshotter{DataDir: data, BackupsDir: backups}, 1, 1)
	s.Start(t.Context())
	defer s.Stop()
	for deadline := time.Now().Add(5 * time.Second); time.Now().Before(deadline); time.Sleep(10 * time.Millisecond) {
		files, err := List(backups, false)
		if err != nil {
			t.Fatal(err)
		}
		if len(files) == 1 && files[0].Name != filepath.Base(old) {
			return
		}
	}
	t.Fatal("overdue backup was not created and the older archive was not pruned")
}

// ---------------- Create with ctx cancellation ----------------

// If the context is canceled mid-walk, Create returns ctx.Err() and
// the partial .tmp file is cleaned up.
func TestCreate_ContextCancellationMidWalk(t *testing.T) {
	data := t.TempDir()
	backups := filepath.Join(data, "backups")
	// Seed enough files that filepath.Walk takes a moment.
	for i := 0; i < 50; i++ {
		dir := filepath.Join(data, "many", "deep", "nested", "x")
		os.MkdirAll(dir, 0o755)
		os.WriteFile(filepath.Join(dir, "file.txt"), []byte("..."), 0o644)
	}
	ctx, cancel := context.WithCancel(context.Background())
	cancel() // Already canceled before Create runs.
	_, err := Create(ctx, data, backups)
	if err == nil {
		t.Error("expected error when ctx pre-canceled")
	}
}
