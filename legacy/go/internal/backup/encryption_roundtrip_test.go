package backup

import (
	"bytes"
	"crypto/sha256"
	"encoding/base64"
	"encoding/hex"
	"io"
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

func TestEncryptedStreamRejectsMissingTerminator(t *testing.T) {
	var encrypted bytes.Buffer
	if err := EncryptStream(&encrypted, bytes.NewReader(make([]byte, chunkSize)), "hunter2"); err != nil {
		t.Fatal(err)
	}
	const chunkPrefix = 4 + nonceLen
	const gcmTag = 16
	truncated := encrypted.Bytes()[:encrypted.Len()-chunkPrefix-gcmTag]
	r, err := NewDecryptReader(bytes.NewReader(truncated), "hunter2")
	if err != nil {
		t.Fatal(err)
	}
	if _, err := io.Copy(io.Discard, r); err == nil {
		t.Fatal("accepted an archive truncated at a valid chunk boundary")
	}
}

func TestDecryptLegacyArchive(t *testing.T) {
	const fixture = "Rk9SR0VEQjEBMDEyMzQ1Njc4OWFiY2RlZgAAACYwMTIzNDU2Nzg5YWLgwaWWzGvj7tGIa4w/YONsLkvRokTWhpE5cAqSge8d4THOC47JAw=="
	data, err := base64.StdEncoding.DecodeString(fixture)
	if err != nil {
		t.Fatal(err)
	}
	r, err := NewDecryptReader(bytes.NewReader(data), "old-passphrase")
	if err != nil {
		t.Fatal(err)
	}
	got, err := io.ReadAll(r)
	if err != nil || string(got) != "legacy backup contents" {
		t.Fatalf("legacy plaintext = %q, %v", got, err)
	}
}
