// Package objectstore stores Forge payloads in an optional shared backend.
package objectstore

import (
	"context"
	"errors"
	"io"
	"os"
	"path"
	"path/filepath"
	"strings"
)

type Store interface {
	Put(ctx context.Context, key string, src io.ReadSeeker, size int64) error
	Open(ctx context.Context, key string) (io.ReadCloser, int64, error)
	Delete(ctx context.Context, key string) error
}

const RemotePrefix = "s3:"

var ErrUnavailable = errors.New("shared object storage is not configured")

// Open reads a stored location using the canonical key derived from its
// owning record. The stored location selects the backend, never another key.
func Open(ctx context.Context, remote Store, location, sharedKey, localDir, localKey string) (io.ReadCloser, int64, error) {
	if key, isRemote := strings.CutPrefix(location, RemotePrefix); isRemote {
		if sharedKey != key || !validKey(key) {
			return nil, 0, errors.New("invalid shared object location")
		}
		if remote == nil {
			return nil, 0, ErrUnavailable
		}
		return remote.Open(ctx, key)
	}
	return OpenLocal(localDir, localKey)
}

func OpenLocal(dir, key string) (*os.File, int64, error) {
	if !validKey(key) {
		return nil, 0, errors.New("invalid local object key")
	}
	root, err := os.OpenRoot(dir)
	if err != nil {
		return nil, 0, err
	}
	defer root.Close()
	file, err := root.Open(filepath.FromSlash(key))
	if err != nil {
		return nil, 0, err
	}
	info, err := file.Stat()
	if err != nil {
		_ = file.Close()
		return nil, 0, err
	}
	if !info.Mode().IsRegular() {
		_ = file.Close()
		return nil, 0, errors.New("local object must be a regular file")
	}
	return file, info.Size(), nil
}

func Delete(ctx context.Context, remote Store, location, sharedKey, localDir, localKey string) error {
	if key, isRemote := strings.CutPrefix(location, RemotePrefix); isRemote {
		if sharedKey != key || !validKey(key) {
			return errors.New("invalid shared object location")
		}
		if remote == nil {
			return ErrUnavailable
		}
		return remote.Delete(ctx, key)
	}
	if !validKey(localKey) {
		return errors.New("invalid local object key")
	}
	root, err := os.OpenRoot(localDir)
	if err != nil {
		return err
	}
	defer root.Close()
	return root.Remove(filepath.FromSlash(localKey))
}

func validKey(key string) bool {
	return key != "" && key != "." && key != ".." && !strings.HasPrefix(key, "../") &&
		!path.IsAbs(key) && path.Clean(key) == key && !strings.ContainsAny(key, "\\\x00\r\n")
}
