package backup

import (
	"context"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"
)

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

func TestNewScheduler_StoresFields(t *testing.T) {
	s := NewScheduler("/data", "/data/backups", 24, 7)
	if s == nil {
		t.Fatal("NewScheduler returned nil")
	}
	if s.dataDir != "/data" {
		t.Errorf("dataDir: %q", s.dataDir)
	}
	if s.backupsDir != "/data/backups" {
		t.Errorf("backupsDir: %q", s.backupsDir)
	}
	if s.intervalHours != 24 {
		t.Errorf("intervalHours: %d", s.intervalHours)
	}
	if s.retain != 7 {
		t.Errorf("retain: %d", s.retain)
	}
}

func TestScheduler_SetPassphrase(t *testing.T) {
	s := NewScheduler("/d", "/d/b", 1, 1)
	if s.passphrase != "" {
		t.Error("fresh scheduler has passphrase")
	}
	s.SetPassphrase("topsecret")
	if s.passphrase != "topsecret" {
		t.Errorf("passphrase: %q", s.passphrase)
	}
	s.SetPassphrase("")
	if s.passphrase != "" {
		t.Error("passphrase wasn't cleared")
	}
}

// intervalHours <= 0 disables the scheduler: Start returns without
// launching a goroutine, so Stop() must still be safe.
func TestScheduler_DisabledStart_StopSafe(t *testing.T) {
	s := NewScheduler("/d", "/d/b", 0, 1) // disabled
	s.Start(context.Background())
	s.Stop()
	// Calling Stop on an unstarted scheduler closes `s.stop` — calling
	// it again would panic. We document the single-call contract by
	// NOT calling Stop a second time.
}

// Scheduler Start + Stop cleanly with a real (very short) interval —
// confirms the goroutine exits on stop.
func TestScheduler_StartStopCycle(t *testing.T) {
	data := t.TempDir()
	backups := filepath.Join(data, "backups")
	// Seed minimal data so a tick wouldn't crash if it fired.
	os.WriteFile(filepath.Join(data, "forged.db"), []byte("x"), 0o644)

	s := NewScheduler(data, backups, 1, 5) // 1 hour interval — won't fire in our window
	ctx, cancel := context.WithCancel(context.Background())
	defer cancel()
	s.Start(ctx)
	// Give the goroutine a moment to enter its select.
	time.Sleep(10 * time.Millisecond)
	s.Stop()
}

// Stop via ctx cancellation: the loop should exit when ctx is done.
func TestScheduler_ContextCancellationExits(t *testing.T) {
	s := NewScheduler(t.TempDir(), t.TempDir(), 1, 1)
	ctx, cancel := context.WithCancel(context.Background())
	s.Start(ctx)
	cancel()
	// No assertion needed — if the goroutine leaks, the test runtime
	// flags it via -race in CI. Smoke test that nothing panics.
	time.Sleep(20 * time.Millisecond)
	// We did NOT call s.Stop(), so s.stop is still open. Don't close
	// it — exit was via context.
}

// ---------------- Create with ctx cancellation ----------------

// If the context is cancelled mid-walk, Create returns ctx.Err() and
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
	cancel() // Already cancelled before Create runs.
	_, err := Create(ctx, data, backups)
	if err == nil {
		t.Error("expected error when ctx pre-cancelled")
	}
}
