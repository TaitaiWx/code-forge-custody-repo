// Package registry provides a content-addressed blob store + protocol handlers
// for Docker (OCI), npm, Maven, and PyPI on top of the same POSIX volume.
//
// Layout (under <data-dir>/registry):
//
//	blobs/sha256/ab/abcd... - content-addressed blobs (any registry's payload)
//	uploads/<uuid>          - in-progress uploads (chunked)
//
// Package versions and upload sessions are tracked in the instance database.
package registry

import (
	"context"
	"crypto/sha256"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strings"
	"time"

	"golang.org/x/sys/unix"

	"github.com/fengwenxuan/forged/internal/store"
)

// BlobStore is the on-disk content-addressed store.
type BlobStore struct {
	root string // <data-dir>/registry
	st   *store.Store
}

func New(dataDir string, st *store.Store) (*BlobStore, error) {
	root := filepath.Join(dataDir, "registry")
	for _, d := range []string{
		filepath.Join(root, "blobs", "sha256"),
		filepath.Join(root, "uploads"),
	} {
		if err := os.MkdirAll(d, 0o755); err != nil {
			return nil, err
		}
	}
	return &BlobStore{root: root, st: st}, nil
}

func (b *BlobStore) Root() string { return b.root }

// blobPath returns blobs/sha256/ab/abcd... — sharded by first 2 hex chars to
// keep filesystem dirs reasonably sized.
func (b *BlobStore) blobPath(digest string) (string, error) {
	value, ok := strings.CutPrefix(digest, "sha256:")
	if !ok || len(value) != 64 {
		return "", fmt.Errorf("bad digest: %q", digest)
	}
	if _, err := hex.DecodeString(value); err != nil || strings.ToLower(value) != value {
		return "", fmt.Errorf("bad digest: %q", digest)
	}
	return filepath.Join(b.root, "blobs", "sha256", value[:2], value), nil
}

// PathForDigest returns the on-disk path for a blob digest. Used by the
// background scrubber; ok=false on bad digest format.
func (b *BlobStore) PathForDigest(digest string) (string, bool) {
	p, err := b.blobPath(digest)
	if err != nil {
		return "", false
	}
	return p, true
}

// HasBlob reports whether the digest already exists on disk.
func (b *BlobStore) HasBlob(digest string) (int64, bool) {
	p, err := b.blobPath(digest)
	if err != nil {
		return 0, false
	}
	st, err := os.Stat(p)
	if err != nil {
		return 0, false
	}
	return st.Size(), true
}

// ReadBlob opens the blob for streaming. Caller closes.
func (b *BlobStore) ReadBlob(digest string) (io.ReadCloser, int64, error) {
	p, err := b.blobPath(digest)
	if err != nil {
		return nil, 0, err
	}
	st, err := os.Stat(p)
	if err != nil {
		return nil, 0, err
	}
	f, err := os.Open(p)
	if err != nil {
		return nil, 0, err
	}
	return f, st.Size(), nil
}

// WriteBlob streams body into a sha256-addressed file, returning the canonical
// digest + size. Atomic: writes to a temp file then renames.
func (b *BlobStore) WriteBlob(body io.Reader) (digest string, size int64, err error) {
	return b.writeBlob(context.Background(), body, "", nil)
}

// writeBlob stages the request outside the shared-volume lock, then installs
// the content and commits its database records while GC is excluded.
func (b *BlobStore) writeBlob(ctx context.Context, body io.Reader, expected string, commit func(string, int64) error) (string, int64, error) {
	return b.writeBlobWithInstall(ctx, body, expected, func(digest string, size int64, install func() error) error {
		if err := install(); err != nil {
			return err
		}
		if commit != nil {
			return commit(digest, size)
		}
		return nil
	})
}

func (b *BlobStore) writeBlobWithInstall(ctx context.Context, body io.Reader, expected string,
	publish func(string, int64, func() error) error) (string, int64, error) {
	tmp, err := os.CreateTemp(filepath.Join(b.root, "uploads"), "blob-*")
	if err != nil {
		return "", 0, err
	}
	tmpName := tmp.Name()
	defer os.Remove(tmpName) // no-op if rename succeeded
	defer tmp.Close()
	if err := unix.Flock(int(tmp.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		return "", 0, err
	}

	h := sha256.New()
	mw := io.MultiWriter(tmp, h)
	n, err := io.Copy(mw, body)
	if err != nil {
		return "", 0, err
	}
	if err := tmp.Sync(); err != nil {
		return "", 0, err
	}
	digest := "sha256:" + hex.EncodeToString(h.Sum(nil))
	if expected != "" && digest != expected {
		return "", 0, fmt.Errorf("%w: got %s, expected %s", errDigestMismatch, digest, expected)
	}
	lock, err := b.lockRegistry(ctx, ".blob-gc.lock", unix.LOCK_SH, true)
	if err != nil {
		return "", 0, err
	}
	defer lock.Close()
	return digest, n, publish(digest, n, func() error { return b.installBlob(tmpName, digest) })
}

func (b *BlobStore) installBlob(src, digest string) error {
	dst, err := b.blobPath(digest)
	if err != nil {
		return err
	}
	if _, exists := b.HasBlob(digest); exists {
		return nil
	}
	if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
		return err
	}
	// Concurrent publishers may install identical content, which is safe.
	return os.Rename(src, dst)
}

// TryLockBlobGC reserves the shared volume for collection. A nil lock with
// no error means an active publisher or another collector holds the lock.
func (b *BlobStore) TryLockBlobGC(ctx context.Context) (*os.File, error) {
	return b.lockRegistry(ctx, ".blob-gc.lock", unix.LOCK_EX, false)
}

// TryLockMaintenance serializes periodic storage maintenance across replicas
// that share a registry volume. Publication is coordinated separately.
func (b *BlobStore) TryLockMaintenance(ctx context.Context) (*os.File, error) {
	return b.lockRegistry(ctx, ".maintenance.lock", unix.LOCK_EX, false)
}

func (b *BlobStore) lockRegistry(ctx context.Context, name string, mode int, wait bool) (*os.File, error) {
	if err := ctx.Err(); err != nil {
		return nil, err
	}
	f, err := os.OpenFile(filepath.Join(b.root, name), os.O_RDWR|os.O_CREATE, 0o600)
	if err != nil {
		return nil, err
	}
	for {
		err := unix.Flock(int(f.Fd()), mode|unix.LOCK_NB)
		if err == nil {
			return f, nil
		}
		if !errors.Is(err, unix.EWOULDBLOCK) || !wait {
			_ = f.Close()
			if errors.Is(err, unix.EWOULDBLOCK) {
				return nil, nil
			}
			return nil, err
		}
		select {
		case <-ctx.Done():
			_ = f.Close()
			return nil, ctx.Err()
		case <-time.After(50 * time.Millisecond):
		}
	}
}

func (b *BlobStore) publishVersion(ctx context.Context, body io.Reader, version store.PackageVersion, mediaType string) (string, error) {
	digest, _, err := b.writePackageBlob(ctx, body, "", func(digest string, size int64, install func() error) error {
		version.Digest, version.Size = digest, size
		return b.st.PublishPackageVersionBlob(ctx, version, mediaType, nil, install)
	})
	return digest, err
}

func (b *BlobStore) writePackageBlob(ctx context.Context, body io.Reader, expected string,
	publish func(string, int64, func() error) error) (string, int64, error) {
	return b.writeBlobWithInstall(ctx, body, expected, func(digest string, size int64, install func() error) error {
		installed := false
		err := publish(digest, size, func() error {
			err := install()
			installed = err == nil
			return err
		})
		if err != nil && installed {
			// Keep a newly installed file visible to GC if a commit failed
			// after the rename. The shared lock is still held.
			cleanup, cancel := context.WithTimeout(context.WithoutCancel(ctx), 3*time.Second)
			defer cancel()
			err = errors.Join(err, b.st.UpsertBlob(cleanup, digest, size, "application/octet-stream"))
		}
		return err
	})
}

// UploadPath returns where chunked uploads-in-progress live.
func (b *BlobStore) UploadPath(uuid string) string {
	return filepath.Join(b.root, "uploads", "session-"+uuid)
}
