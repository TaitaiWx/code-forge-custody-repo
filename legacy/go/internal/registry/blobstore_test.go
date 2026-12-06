package registry

import (
	"bytes"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/store/storetest"
)

// Direct UT for the registry.BlobStore. The blob store is the storage
// backbone for every package upload (Docker, npm, maven, pypi) — a
// regression in its digest computation, atomic rename, or chunked-
// upload state machine corrupts every artifact pushed.

func newTestBlobStore(t *testing.T) (*BlobStore, *store.Store) {
	t.Helper()
	dir := t.TempDir()
	dbPath := filepath.Join(dir, "test.db")
	storetest.WriteMigrated(t, dbPath)
	st, err := store.Open(dbPath)
	if err != nil {
		t.Fatalf("store: %v", err)
	}
	if err := st.Migrate(context.Background()); err != nil {
		t.Fatalf("migrate: %v", err)
	}
	t.Cleanup(func() { st.Close() })

	bs, err := New(dir, st)
	if err != nil {
		t.Fatalf("blobstore: %v", err)
	}
	return bs, st
}

func TestBlobPublicationHoldsVolumeLockThroughMetadataCommit(t *testing.T) {
	first, st := newTestBlobStore(t)
	peer, err := New(filepath.Dir(first.Root()), st)
	if err != nil {
		t.Fatal(err)
	}
	duringCommit := make(chan struct{})
	releaseCommit := make(chan struct{})
	finished := make(chan error, 1)
	go func() {
		_, _, err := first.writeBlob(t.Context(), strings.NewReader("layer"), "", func(digest string, size int64) error {
			close(duringCommit)
			<-releaseCommit
			return st.UpsertBlob(t.Context(), digest, size, "application/octet-stream")
		})
		finished <- err
	}()
	select {
	case <-duringCommit:
	case err := <-finished:
		t.Fatalf("publication exited before its commit: %v", err)
	}
	lock, lockErr := peer.TryLockBlobGC(t.Context())
	close(releaseCommit)
	if lock != nil {
		_ = lock.Close()
	}
	if err := <-finished; err != nil {
		t.Fatal(err)
	}
	if lockErr != nil || lock != nil {
		t.Fatalf("collection was not excluded during the commit: lock=%v err=%v", lock, lockErr)
	}
	lock, err = peer.TryLockBlobGC(t.Context())
	if err != nil || lock == nil {
		t.Fatalf("collection lock not available after commit: lock=%v err=%v", lock, err)
	}
	_ = lock.Close()
}

// sha256OfString helps assertions read naturally.
func sha256OfString(s string) string {
	sum := sha256.Sum256([]byte(s))
	return "sha256:" + hex.EncodeToString(sum[:])
}

// ---------------- WriteBlob: digest correctness ----------------

func TestWriteBlob_ComputesCorrectDigest(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	body := []byte("hello world\n")
	digest, size, err := bs.WriteBlob(bytes.NewReader(body))
	if err != nil {
		t.Fatalf("write: %v", err)
	}
	want := sha256OfString("hello world\n")
	if digest != want {
		t.Errorf("digest: got %q, want %q", digest, want)
	}
	if size != int64(len(body)) {
		t.Errorf("size: got %d, want %d", size, len(body))
	}
}

func TestWriteBlob_EmptyBlob(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	digest, size, err := bs.WriteBlob(bytes.NewReader(nil))
	if err != nil {
		t.Fatalf("empty write: %v", err)
	}
	// SHA-256 of empty input is well-known.
	want := "sha256:e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
	if digest != want {
		t.Errorf("empty digest: got %q, want %q", digest, want)
	}
	if size != 0 {
		t.Errorf("empty size: got %d", size)
	}
}

// Same content written twice yields the same digest + only one on-disk
// copy (content-addressed dedup).
func TestWriteBlob_DedupOnSameContent(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	body := []byte("dedup-me")
	d1, _, _ := bs.WriteBlob(bytes.NewReader(body))
	d2, _, _ := bs.WriteBlob(bytes.NewReader(body))
	if d1 != d2 {
		t.Errorf("two writes of same content produced different digests: %s vs %s", d1, d2)
	}
	// The on-disk file should exist exactly once.
	path, ok := bs.PathForDigest(d1)
	if !ok {
		t.Fatal("PathForDigest false after WriteBlob")
	}
	st, err := os.Stat(path)
	if err != nil {
		t.Fatalf("stat: %v", err)
	}
	if st.Size() != int64(len(body)) {
		t.Errorf("on-disk size: %d, want %d", st.Size(), len(body))
	}
}

// ---------------- HasBlob ----------------

func TestHasBlob_FalseForMissing(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	_, ok := bs.HasBlob("sha256:" + strings.Repeat("0", 64))
	if ok {
		t.Error("HasBlob returned true for nonexistent digest")
	}
}

func TestHasBlob_TrueAfterWrite(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	digest, _, _ := bs.WriteBlob(bytes.NewReader([]byte("present")))
	size, ok := bs.HasBlob(digest)
	if !ok {
		t.Fatal("HasBlob false for just-written blob")
	}
	if size != 7 { // len("present")
		t.Errorf("size: %d", size)
	}
}

// ---------------- PathForDigest path-traversal guard ----------------

// Malformed digests must either be rejected OR the resulting path must
// stay under the blob root. The actually-dangerous case is path
// traversal escaping the root.
func TestPathForDigest_RejectsTraversalOrStaysUnderRoot(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	cases := []string{
		"sha256:../../etc/passwd",
		"sha256:..\\..\\windows",
		"sha256:/absolute/path",
		"not-a-digest",
		"sha256:short",
		"",
	}
	for _, c := range cases {
		path, ok := bs.PathForDigest(c)
		if ok {
			// If accepted, the path MUST be under root — never escape.
			rel, err := filepath.Rel(bs.Root(), path)
			if err != nil || strings.HasPrefix(rel, "..") {
				t.Errorf("PathForDigest(%q) returned path that escapes root: %q (rel=%q)",
					c, path, rel)
			}
		}
	}
}

// PathForDigest must always be UNDER the blob root.
func TestPathForDigest_AlwaysUnderRoot(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	digest, _, _ := bs.WriteBlob(bytes.NewReader([]byte("test")))
	path, ok := bs.PathForDigest(digest)
	if !ok {
		t.Fatal("PathForDigest false")
	}
	rel, err := filepath.Rel(bs.Root(), path)
	if err != nil {
		t.Fatalf("rel: %v", err)
	}
	if strings.HasPrefix(rel, "..") {
		t.Errorf("path escapes blob root: rel=%q", rel)
	}
}

// ---------------- ReadBlob round-trip ----------------

func TestReadBlob_RoundTrip(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	want := []byte("read-back-content")
	digest, _, _ := bs.WriteBlob(bytes.NewReader(want))

	rc, size, err := bs.ReadBlob(digest)
	if err != nil {
		t.Fatalf("read: %v", err)
	}
	defer rc.Close()
	got, _ := io.ReadAll(rc)
	if !bytes.Equal(got, want) {
		t.Errorf("content mismatch: got %q, want %q", got, want)
	}
	if size != int64(len(want)) {
		t.Errorf("size: %d, want %d", size, len(want))
	}
}

func TestReadBlob_UnknownDigestErrors(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	_, _, err := bs.ReadBlob("sha256:" + strings.Repeat("a", 64))
	if err == nil {
		t.Error("ReadBlob on missing blob: no error")
	}
}

// ---------------- New: dir creation ----------------

func TestNew_CreatesDirectoryStructure(t *testing.T) {
	dir := t.TempDir()
	dbPath := filepath.Join(dir, "test.db")
	storetest.WriteMigrated(t, dbPath)
	st, err := store.Open(dbPath)
	if err != nil {
		t.Fatal(err)
	}
	defer st.Close()
	st.Migrate(context.Background())
	bs, err := New(dir, st)
	if err != nil {
		t.Fatalf("New: %v", err)
	}
	// The blob root should now contain blobs/ and uploads/.
	for _, sub := range []string{"blobs/sha256", "uploads"} {
		if _, err := os.Stat(filepath.Join(bs.Root(), sub)); err != nil {
			t.Errorf("New didn't create %s: %v", sub, err)
		}
	}
}
