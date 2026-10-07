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

// ---------------- Chunked upload (the OCI v2 PUT flow) ----------------

func TestChunkedUpload_FullRoundTrip(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	uuid := "test-upload-1"

	// Append in three chunks.
	chunks := [][]byte{[]byte("chunk-one"), []byte("chunk-two"), []byte("chunk-three")}
	totalLen := int64(0)
	for _, c := range chunks {
		n, err := bs.AppendChunk(uuid, bytes.NewReader(c))
		if err != nil {
			t.Fatalf("append: %v", err)
		}
		totalLen += int64(len(c))
		if n != totalLen {
			t.Errorf("AppendChunk total: got %d, want %d", n, totalLen)
		}
	}

	// Compute expected digest of concatenated content.
	full := bytes.Join(chunks, nil)
	expected := sha256OfString(string(full))

	// Finalize.
	digest, size, err := bs.FinalizeUpload(uuid, expected)
	if err != nil {
		t.Fatalf("finalize: %v", err)
	}
	if digest != expected {
		t.Errorf("digest: got %q, want %q", digest, expected)
	}
	if size != totalLen {
		t.Errorf("size: got %d, want %d", size, totalLen)
	}

	// After finalize, the upload session file should be gone (renamed
	// into the blob store).
	if _, err := os.Stat(bs.UploadPath(uuid)); !os.IsNotExist(err) {
		t.Errorf("upload session file still present after finalize")
	}
	// And the blob should now be readable.
	if _, ok := bs.HasBlob(digest); !ok {
		t.Errorf("HasBlob false after finalize")
	}
}

// Finalize with wrong digest must fail — the whole point of digest
// verification is to catch corrupted uploads.
func TestChunkedUpload_DigestMismatchRejected(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	uuid := "bad-upload"
	bs.AppendChunk(uuid, bytes.NewReader([]byte("real content")))

	// Claim the digest of a different string.
	wrongDigest := sha256OfString("not what we wrote")
	_, _, err := bs.FinalizeUpload(uuid, wrongDigest)
	if err == nil {
		t.Error("FinalizeUpload with mismatched digest: no error (corruption check broken)")
	}
	if !strings.Contains(err.Error(), "mismatch") {
		t.Errorf("error message should say 'mismatch': %v", err)
	}
}

// Finalize with empty expectedDigest skips the check (server-computed digest used).
func TestChunkedUpload_FinalizeWithEmptyDigestAcceptsAny(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	uuid := "any-upload"
	bs.AppendChunk(uuid, bytes.NewReader([]byte("any content")))
	digest, _, err := bs.FinalizeUpload(uuid, "")
	if err != nil {
		t.Fatalf("finalize with empty: %v", err)
	}
	want := sha256OfString("any content")
	if digest != want {
		t.Errorf("digest: %q vs %q", digest, want)
	}
}

func TestChunkedUpload_FinalizeUnknownUUIDErrors(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	_, _, err := bs.FinalizeUpload("never-existed", "")
	if err == nil {
		t.Error("FinalizeUpload on unknown UUID: no error")
	}
}

func TestCancelUpload_RemovesSessionFile(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	uuid := "cancel-me"
	bs.AppendChunk(uuid, bytes.NewReader([]byte("partial")))
	if _, err := os.Stat(bs.UploadPath(uuid)); err != nil {
		t.Fatalf("session file not created: %v", err)
	}
	bs.CancelUpload(uuid)
	if _, err := os.Stat(bs.UploadPath(uuid)); !os.IsNotExist(err) {
		t.Errorf("CancelUpload didn't remove session file")
	}
}

// Cancel on never-existed: must be safe.
func TestCancelUpload_UnknownUUIDIsSafe(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	bs.CancelUpload("nope") // must not panic
}

// ---------------- Meta read/write ----------------

func TestMetaReadWrite_RoundTrip(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	rel := filepath.Join("manifests", "alice", "r", "v1.0.0")
	want := []byte(`{"mediaType":"application/vnd.oci.image.manifest.v1+json"}`)
	if err := bs.WriteMeta(rel, want); err != nil {
		t.Fatalf("write meta: %v", err)
	}
	got, err := bs.ReadMeta(rel)
	if err != nil {
		t.Fatalf("read meta: %v", err)
	}
	if !bytes.Equal(got, want) {
		t.Errorf("meta mismatch: got %q, want %q", got, want)
	}
}

func TestReadMeta_MissingReturnsError(t *testing.T) {
	bs, _ := newTestBlobStore(t)
	_, err := bs.ReadMeta("nonexistent/path")
	if err == nil {
		t.Error("ReadMeta on missing path: no error")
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
	// The blob root should now contain blobs/, uploads/, meta/.
	for _, sub := range []string{"blobs/sha256", "uploads", "meta"} {
		if _, err := os.Stat(filepath.Join(bs.Root(), sub)); err != nil {
			t.Errorf("New didn't create %s: %v", sub, err)
		}
	}
}
