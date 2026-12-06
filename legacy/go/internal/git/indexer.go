package git

import (
	"context"
	"os"
	"path/filepath"
	"strconv"
	"strings"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing/object"
	"golang.org/x/sys/unix"
)

const (
	maxIndexFileSize  = 256 * 1024 // skip files > 256KB
	maxIndexFileCount = 10000      // soft cap per repo
)

// LockRepositoryIndex serializes post-push snapshots across Go and Rust.
// Take the shared repository location lock before acquiring this lock.
func (s *Service) LockRepositoryIndex(ctx context.Context, repoID int64) (*os.File, error) {
	return waitForFileLock(ctx, filepath.Join(s.root, ".forged-repo-index", strconv.FormatInt(repoID, 10)), unix.LOCK_EX)
}

// IndexableFile is one file's content that should go into the search index.
type IndexableFile struct {
	Path    string
	Content string
}

// CollectIndexable walks the tree at ref and returns text files suitable for
// full-text indexing (skipping binaries, large files, vendored dirs, etc.).
func (s *Service) CollectIndexable(owner, name, ref string) ([]IndexableFile, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	hash, err := resolveRef(repo, ref)
	if err != nil {
		return nil, err
	}
	commit, err := repo.CommitObject(hash)
	if err != nil {
		return nil, err
	}
	tree, err := commit.Tree()
	if err != nil {
		return nil, err
	}
	var out []IndexableFile
	count := 0
	err = tree.Files().ForEach(func(f *object.File) error {
		if count >= maxIndexFileCount {
			return nil
		}
		if f.Size > maxIndexFileSize {
			return nil
		}
		if shouldSkipPath(f.Name) {
			return nil
		}
		// Skip likely-binary files.
		bin, err := f.IsBinary()
		if err != nil {
			return nil
		}
		if bin {
			return nil
		}
		content, err := f.Contents()
		if err != nil {
			return nil
		}
		out = append(out, IndexableFile{Path: f.Name, Content: content})
		count++
		return nil
	})
	return out, err
}

func shouldSkipPath(p string) bool {
	skipDirs := []string{
		"node_modules/", "vendor/", "dist/", "build/", ".git/", "target/",
		".next/", ".cache/", ".venv/", "__pycache__/", ".idea/",
	}
	low := strings.ToLower(p)
	for _, d := range skipDirs {
		if strings.HasPrefix(low, d) || strings.Contains(low, "/"+d) {
			return true
		}
	}
	skipSuffix := []string{
		".min.js", ".min.css", ".map", ".lock", ".sum",
	}
	for _, s := range skipSuffix {
		if strings.HasSuffix(low, s) {
			return true
		}
	}
	return false
}
