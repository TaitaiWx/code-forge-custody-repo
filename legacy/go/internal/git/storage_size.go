package git

import (
	"errors"
	"io/fs"
	"path/filepath"
)

// RepositoryStorageBytes measures regular files in a bare repository,
// including any quarantined pack currently staged by receive-pack.
func RepositoryStorageBytes(path string) (int64, error) {
	var size int64
	err := filepath.WalkDir(path, func(current string, entry fs.DirEntry, walkErr error) error {
		if errors.Is(walkErr, fs.ErrNotExist) && current != path {
			return nil // Git can retire a pack or temporary object during a walk.
		}
		if walkErr != nil || entry.IsDir() {
			return walkErr
		}
		info, err := entry.Info()
		if errors.Is(err, fs.ErrNotExist) {
			return nil
		}
		if err != nil {
			return err
		}
		if info.Mode().IsRegular() {
			size += info.Size()
		}
		return nil
	})
	return size, err
}
