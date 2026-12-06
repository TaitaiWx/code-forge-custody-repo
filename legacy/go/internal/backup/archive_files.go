package backup

import (
	"archive/tar"
	"context"
	"errors"
	"fmt"
	"io"
	"os"
	"path/filepath"
)

type archiveTree struct {
	dataRoot   string
	excluded   map[string]bool
	skipSQLite bool
	writer     *tar.Writer
}

func (s Snapshotter) archiveTree(writer *tar.Writer, omit []string) (archiveTree, error) {
	root, err := filepath.EvalSymlinks(s.DataDir)
	if err != nil {
		return archiveTree{}, err
	}
	root, err = filepath.Abs(root)
	if err != nil {
		return archiveTree{}, err
	}
	tree := archiveTree{dataRoot: root, excluded: make(map[string]bool), skipSQLite: s.Postgres || s.SQLitePath != "", writer: writer}
	for _, path := range append([]string{s.BackupsDir}, omit...) {
		if path == "" {
			continue
		}
		if err := tree.exclude(path); err != nil {
			return archiveTree{}, err
		}
	}
	if tree.excluded[root] {
		return archiveTree{}, errors.New("cannot exclude the entire data directory from a backup")
	}
	return tree, nil
}

func (t archiveTree) exclude(path string) error {
	abs, err := filepath.Abs(path)
	if err != nil {
		return err
	}
	t.excluded[abs] = true
	resolved, err := filepath.EvalSymlinks(abs)
	if err == nil {
		t.excluded[resolved] = true
		return nil
	}
	if errors.Is(err, os.ErrNotExist) {
		// A manual CLI output file may not exist yet. Resolve its existing
		// parent so a symlink in the data directory path is handled as well.
		parent, err := filepath.EvalSymlinks(filepath.Dir(abs))
		if err == nil {
			t.excluded[filepath.Join(parent, filepath.Base(abs))] = true
		}
		return nil
	}
	return err
}

func (t archiveTree) walk(ctx context.Context, source, prefix string) error {
	return filepath.Walk(source, func(path string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		if err := ctx.Err(); err != nil {
			return err
		}
		rel, err := filepath.Rel(source, path)
		if err != nil {
			return err
		}
		name := filepath.Join(prefix, rel)
		if name == "." {
			return nil
		}
		if t.excluded[path] || t.omit(name) {
			if info.IsDir() {
				return filepath.SkipDir
			}
			return nil
		}
		if IsPostgresDumpEntry(name) {
			return fmt.Errorf("data directory contains reserved backup entry %q", name)
		}
		if info.Mode()&os.ModeSymlink != 0 && managedDirectory(name) {
			return t.walkSharedDirectory(ctx, path, name)
		}
		if info.Mode()&os.ModeSymlink != 0 && (name == ".internal_token" || name == "ssh_host_ed25519") {
			return t.writeSharedKey(ctx, path, name)
		}
		if info.IsDir() || info.Mode().IsRegular() {
			return t.writeEntry(ctx, path, info, name)
		}
		return nil
	})
}

func (t archiveTree) omit(name string) bool {
	switch name {
	case "ci-cache", "registry/uploads", "registry/.blob-gc.lock", "registry/.maintenance.lock":
		return true
	case "forged.db", "forged.db-wal", "forged.db-shm", "forged.db-journal":
		return t.skipSQLite
	default:
		return false
	}
}

func managedDirectory(name string) bool {
	switch name {
	case "repos", "registry", "lfs", "artifacts", "release-assets":
		return true
	default:
		return false
	}
}

func (t archiveTree) walkSharedDirectory(ctx context.Context, path, name string) error {
	resolved, err := filepath.EvalSymlinks(path)
	if err != nil {
		return err
	}
	info, err := os.Stat(resolved)
	if err != nil {
		return err
	}
	rel, err := filepath.Rel(resolved, t.dataRoot)
	if err != nil {
		return err
	}
	if !info.IsDir() || filepath.IsLocal(rel) {
		return fmt.Errorf("invalid shared directory for %s: %q", name, resolved)
	}
	return t.walk(ctx, resolved, name)
}

func (t archiveTree) writeSharedKey(ctx context.Context, path, name string) error {
	info, err := os.Stat(path)
	if err != nil {
		return err
	}
	if !info.Mode().IsRegular() {
		return fmt.Errorf("invalid key file %s", name)
	}
	return t.writeEntry(ctx, path, info, name)
}

func (t archiveTree) writeEntry(ctx context.Context, path string, info os.FileInfo, name string) error {
	header, err := tar.FileInfoHeader(info, "")
	if err != nil {
		return err
	}
	header.Name = filepath.ToSlash(name)
	if err := t.writer.WriteHeader(header); err != nil || !info.Mode().IsRegular() {
		return err
	}
	f, err := os.Open(path)
	if err != nil {
		return err
	}
	defer f.Close()
	_, err = io.Copy(t.writer, snapshotReader{ctx: ctx, source: f})
	return err
}
