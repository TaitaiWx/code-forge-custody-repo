package registry

import (
	"context"
	"encoding/hex"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"golang.org/x/sys/unix"

	"github.com/fengwenxuan/forged/internal/store"
)

const uploadLifetime = store.PackageUploadLifetime

var (
	errDigestMismatch = errors.New("digest mismatch")
	errUploadRange    = errors.New("chunk does not match the upload offset or declared length")
	errUploadBusy     = errors.New("upload is being updated")
)

func validUploadID(uuid string) bool {
	if len(uuid) != 32 {
		return false
	}
	_, err := hex.DecodeString(uuid)
	return err == nil && strings.ToLower(uuid) == uuid
}

// lockUpload serializes use of one staged payload across Forge instances.
// The database is checked again after acquiring the lock, so a waiter with
// an open inode cannot continue a completed or canceled session.
func (b *BlobStore) lockUpload(uuid string, create bool) (*os.File, error) {
	flags := os.O_RDWR
	if create {
		flags |= os.O_CREATE
	}
	f, err := os.OpenFile(b.UploadPath(uuid), flags, 0o600)
	if err != nil {
		return nil, err
	}
	if err := unix.Flock(int(f.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		_ = f.Close()
		if errors.Is(err, unix.EWOULDBLOCK) {
			return nil, errUploadBusy
		}
		return nil, err
	}
	return f, nil
}

func chunkLength(byteRange string, offset int64) (int64, error) {
	start, end, ok := strings.Cut(byteRange, "-")
	if !ok {
		return 0, errUploadRange
	}
	first, firstErr := strconv.ParseInt(start, 10, 64)
	last, lastErr := strconv.ParseInt(end, 10, 64)
	// Reserve room to read one extra byte and reject an oversized chunk.
	if firstErr != nil || lastErr != nil || first != offset || last < first || last > (1<<63)-3 {
		return 0, errUploadRange
	}
	return last - first + 1, nil
}

func appendUploadChunk(file *os.File, body io.Reader, byteRange string) (int64, error) {
	offset, err := file.Seek(0, io.SeekEnd)
	if err != nil {
		return 0, err
	}
	expected := int64(-1)
	if byteRange != "" {
		expected, err = chunkLength(byteRange, offset)
		if err != nil {
			return offset, err
		}
		body = io.LimitReader(body, expected+1)
	}
	n, err := io.Copy(file, body)
	if err == nil && expected >= 0 && n != expected {
		err = errUploadRange
	}
	if err == nil {
		err = file.Sync()
	}
	if err != nil {
		return offset, errors.Join(err, file.Truncate(offset))
	}
	return offset + n, nil
}

func uploadRange(size int64) string { return fmt.Sprintf("0-%d", max(0, size-1)) }

// PruneStaleUploads clears expired sessions and staging files abandoned by
// interrupted uploads. Active requests hold an exclusive lock on their file.
func (b *BlobStore) PruneStaleUploads(ctx context.Context, now time.Time) error {
	before := now.Add(-uploadLifetime)
	if err := b.st.DeleteExpiredPackageUploads(ctx, before); err != nil {
		return err
	}
	if err := b.st.DeleteExpiredOCIBlobs(ctx, before); err != nil {
		return err
	}
	entries, err := os.ReadDir(filepath.Join(b.root, "uploads"))
	if err != nil {
		return err
	}
	var failures []error
	for _, entry := range entries {
		if err := ctx.Err(); err != nil {
			return err
		}
		if !entry.Type().IsRegular() {
			continue
		}
		name := entry.Name()
		info, err := entry.Info()
		if errors.Is(err, os.ErrNotExist) {
			continue
		}
		if err != nil {
			failures = append(failures, err)
			continue
		}
		if info.ModTime().After(before) {
			continue
		}
		if err := b.pruneStage(ctx, name, before); err != nil {
			failures = append(failures, err)
		}
	}
	return errors.Join(failures...)
}

func (b *BlobStore) pruneStage(ctx context.Context, name string, before time.Time) error {
	if uuid, ok := strings.CutPrefix(name, "session-"); ok && validUploadID(uuid) {
		return b.pruneUploadFile(ctx, uuid, before)
	}
	if strings.HasPrefix(name, "blob-") {
		return b.pruneStagedBlob(filepath.Join(b.root, "uploads", name), before)
	}
	return nil
}

func (b *BlobStore) pruneStagedBlob(path string, before time.Time) error {
	f, err := os.OpenFile(path, os.O_RDWR|unix.O_NOFOLLOW, 0)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer f.Close()
	if err := unix.Flock(int(f.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		if errors.Is(err, unix.EWOULDBLOCK) {
			return nil
		}
		return err
	}
	locked, err := f.Stat()
	if err != nil || locked.ModTime().After(before) {
		return err
	}
	named, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil || !os.SameFile(locked, named) {
		return err
	}
	if err := os.Remove(path); err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return nil
}

func (b *BlobStore) pruneUploadFile(ctx context.Context, uuid string, before time.Time) error {
	f, err := b.lockUpload(uuid, false)
	if errors.Is(err, os.ErrNotExist) || errors.Is(err, errUploadBusy) {
		return nil
	}
	if err != nil {
		return err
	}
	defer f.Close()
	info, err := f.Stat()
	if err != nil || info.ModTime().After(before) {
		return err
	}
	active, err := b.st.PackageUploadExists(ctx, uuid)
	if err != nil || active {
		return err
	}
	if err := os.Remove(f.Name()); err != nil && !errors.Is(err, os.ErrNotExist) {
		return err
	}
	return nil
}
