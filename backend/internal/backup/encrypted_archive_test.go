package backup

import (
	"context"
	"errors"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"
	"time"

	"github.com/fengwenxuan/forged/internal/metrics"
)

func TestListVerifyPruneEncryptedArchives(t *testing.T) {
	data := t.TempDir()
	backups := filepath.Join(data, "backups")
	if err := os.WriteFile(filepath.Join(data, "forged.db"), []byte("dbcontent"), 0o644); err != nil {
		t.Fatal(err)
	}
	path, err := CreateEncrypted(context.Background(), data, backups, "pw")
	if err != nil {
		t.Fatal(err)
	}
	if err := SafeName(filepath.Base(path)); err != nil {
		t.Fatalf("SafeName rejects encrypted archive %s: %v", filepath.Base(path), err)
	}
	if metrics.LastBackupUnix() == 0 {
		t.Error("CreateEncrypted did not record forged_last_backup_seconds")
	}

	files, err := ListWithPassphrase(backups, true, "pw")
	if err != nil {
		t.Fatal(err)
	}
	if len(files) != 1 || !files[0].Encrypted || !files[0].Healthy || files[0].Entries < 1 {
		t.Fatalf("encrypted archive not verified: %+v", files)
	}
	// No passphrase / wrong passphrase: listed but unhealthy, with a clear error.
	files, _ = List(backups, true)
	if len(files) != 1 || files[0].Healthy || !strings.Contains(files[0].Error, "FORGED_BACKUP_PASSPHRASE") {
		t.Fatalf("missing passphrase: %+v", files)
	}
	files, _ = ListWithPassphrase(backups, true, "nope")
	if len(files) != 1 || files[0].Healthy || !strings.Contains(files[0].Error, "wrong passphrase") {
		t.Fatalf("wrong passphrase: %+v", files)
	}
	// Retention must see encrypted archives too.
	old := filepath.Join(backups, "forged-20200101-000000.tar.gz.enc")
	if err := os.WriteFile(old, []byte("x"), 0o600); err != nil {
		t.Fatal(err)
	}
	past := time.Now().Add(-48 * time.Hour)
	_ = os.Chtimes(old, past, past)
	removed, err := Prune(backups, 1)
	if err != nil || len(removed) != 1 || removed[0] != filepath.Base(old) {
		t.Fatalf("prune: %v %v", removed, err)
	}
}

func TestOpenArchive_DetectsByHeaderNotExtension(t *testing.T) {
	dir := t.TempDir()
	plain := filepath.Join(dir, "a.tar.gz")
	if err := os.WriteFile(plain, []byte("plain bytes"), 0o644); err != nil {
		t.Fatal(err)
	}
	// Encrypted file deliberately without the .enc extension.
	if err := os.WriteFile(filepath.Join(dir, "src"), []byte("secret bytes"), 0o644); err != nil {
		t.Fatal(err)
	}
	renamed := filepath.Join(dir, "b.tar.gz")
	if err := EncryptFile(filepath.Join(dir, "src"), renamed, "pw"); err != nil {
		t.Fatal(err)
	}

	r, enc, err := OpenArchive(plain, "")
	if err != nil || enc {
		t.Fatalf("plain: enc=%v err=%v", enc, err)
	}
	r.Close()

	if _, _, err := OpenArchive(renamed, ""); err == nil || !strings.Contains(err.Error(), "FORGED_BACKUP_PASSPHRASE") {
		t.Fatalf("missing passphrase error = %v", err)
	}
	r, enc, err = OpenArchive(renamed, "pw")
	if err != nil || !enc {
		t.Fatalf("encrypted: enc=%v err=%v", enc, err)
	}
	got, err := io.ReadAll(r)
	r.Close()
	if err != nil || string(got) != "secret bytes" {
		t.Fatalf("decrypted %q, %v", got, err)
	}
	r, _, err = OpenArchive(renamed, "bad")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := io.ReadAll(r); !errors.Is(err, ErrWrongPassphrase) {
		t.Fatalf("wrong passphrase err = %v", err)
	}
	r.Close()
}
