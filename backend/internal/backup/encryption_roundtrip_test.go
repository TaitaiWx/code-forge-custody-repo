package backup

import (
	"crypto/sha256"
	"encoding/hex"
	"os"
	"path/filepath"
	"testing"
)

func TestEncryptDecryptRoundTrip(t *testing.T) {
	dir := t.TempDir()
	src := filepath.Join(dir, "data.tar.gz")
	enc := filepath.Join(dir, "data.tar.gz.enc")
	dec := filepath.Join(dir, "data.tar.gz.dec")

	// Make a fake "tar.gz" of arbitrary bytes.
	body := make([]byte, 3<<20) // 3 MiB
	for i := range body {
		body[i] = byte(i & 0xff)
	}
	if err := os.WriteFile(src, body, 0o644); err != nil {
		t.Fatal(err)
	}

	if err := EncryptFile(src, enc, "hunter2"); err != nil {
		t.Fatal(err)
	}
	// Source should be removed after successful encrypt.
	if _, err := os.Stat(src); !os.IsNotExist(err) {
		t.Errorf("src not removed")
	}

	if err := DecryptFile(enc, dec, "hunter2"); err != nil {
		t.Fatal(err)
	}
	got, err := os.ReadFile(dec)
	if err != nil {
		t.Fatal(err)
	}
	hOrig := sha256.Sum256(body)
	hGot := sha256.Sum256(got)
	if hex.EncodeToString(hOrig[:]) != hex.EncodeToString(hGot[:]) {
		t.Errorf("round-trip mismatch")
	}

	// Wrong passphrase must fail.
	if err := DecryptFile(enc, dec+".bad", "wrong"); err == nil {
		t.Error("expected decrypt to fail with wrong passphrase")
	}
}
