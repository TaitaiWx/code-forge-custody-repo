package git

import (
	"errors"
	"fmt"
	"path/filepath"
	"strings"
	"time"

	"github.com/go-git/go-billy/v5"
	"github.com/go-git/go-billy/v5/memfs"
	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/object"
	"github.com/go-git/go-git/v5/storage/memory"
)

// FileEdit creates or updates a single file at `path` on `branch` with `content`,
// committing under (authorName, authorEmail) with `message`. Branch must exist.
// Returns new commit SHA.
func (s *Service) FileEdit(owner, name, branch, path, content, authorName, authorEmail, message string) (string, error) {
	return s.fileMutate(owner, name, branch, path, content, false, authorName, authorEmail, message)
}

// FileDelete removes `path` on `branch` and commits the change.
func (s *Service) FileDelete(owner, name, branch, path, authorName, authorEmail, message string) (string, error) {
	return s.fileMutate(owner, name, branch, path, "", true, authorName, authorEmail, message)
}

// InitFirstCommit creates the very first commit in an empty repo, putting
// `path` (e.g. "README.md") with `content`. Sets `branch` to point at it.
// Errors if the branch already exists (use FileEdit instead).
func (s *Service) InitFirstCommit(owner, name, branch, path, content, authorName, authorEmail, message string) (string, error) {
	if path == "" || strings.HasPrefix(path, "/") || strings.Contains(path, "..") {
		return "", errors.New("invalid path")
	}
	if message == "" {
		message = "Initial commit"
	}
	bare := s.Path(owner, name)
	repo, err := gogit.PlainOpen(bare)
	if err != nil {
		return "", mapErr(err)
	}
	branchRef := plumbing.NewBranchReferenceName(branch)
	if _, err := repo.Reference(branchRef, true); err == nil {
		return "", errors.New("branch already exists")
	}

	storer := memory.NewStorage()
	fs := memfs.New()
	if err := writeFileTree(fs, path, []byte(content)); err != nil {
		return "", err
	}
	tmpRepo, err := gogit.Init(storer, fs)
	if err != nil {
		return "", err
	}
	wt, err := tmpRepo.Worktree()
	if err != nil {
		return "", err
	}
	if err := stageAll(wt, fs, ""); err != nil {
		return "", err
	}
	when := time.Now()
	newSHA, err := wt.Commit(message, &gogit.CommitOptions{
		Author:    &object.Signature{Name: authorName, Email: authorEmail, When: when},
		Committer: &object.Signature{Name: authorName, Email: authorEmail, When: when},
	})
	if err != nil {
		return "", fmt.Errorf("commit: %w", err)
	}
	if err := copyObjects(storer, repo); err != nil {
		return "", err
	}
	if err := repo.Storer.SetReference(plumbing.NewHashReference(branchRef, newSHA)); err != nil {
		return "", fmt.Errorf("set ref: %w", err)
	}
	// Make sure HEAD points at the new branch (Init() may have set it to a
	// different default; here we explicitly anchor it).
	if err := repo.Storer.SetReference(plumbing.NewSymbolicReference(plumbing.HEAD, branchRef)); err != nil {
		return "", fmt.Errorf("set HEAD: %w", err)
	}
	return newSHA.String(), nil
}

func (s *Service) fileMutate(owner, name, branch, path, content string, del bool, authorName, authorEmail, message string) (string, error) {
	if path == "" || strings.HasPrefix(path, "/") || strings.Contains(path, "..") {
		return "", errors.New("invalid path")
	}
	if message == "" {
		if del {
			message = "Delete " + path
		} else {
			message = "Update " + path
		}
	}
	bare := s.Path(owner, name)
	repo, err := gogit.PlainOpen(bare)
	if err != nil {
		return "", mapErr(err)
	}
	branchRef := plumbing.NewBranchReferenceName(branch)
	headRef, err := repo.Reference(branchRef, true)
	if err != nil {
		return "", fmt.Errorf("branch %q: %w", branch, mapErr(err))
	}
	parent, err := repo.CommitObject(headRef.Hash())
	if err != nil {
		return "", err
	}
	parentTree, err := parent.Tree()
	if err != nil {
		return "", err
	}

	storer := memory.NewStorage()
	fs := memfs.New()
	// Materialize the parent tree into memfs.
	_ = parentTree.Files().ForEach(func(f *object.File) error {
		w, err := fs.Create(f.Name)
		if err != nil {
			return nil
		}
		rc, err := f.Reader()
		if err == nil {
			defer rc.Close()
			buf := make([]byte, 64*1024)
			for {
				n, e := rc.Read(buf)
				if n > 0 {
					_, _ = w.Write(buf[:n])
				}
				if e != nil {
					break
				}
			}
		}
		w.Close()
		return nil
	})

	// Apply the mutation.
	if del {
		if err := fs.Remove(path); err != nil {
			return "", fmt.Errorf("delete %s: %w", path, err)
		}
	} else {
		if err := writeFileTree(fs, path, []byte(content)); err != nil {
			return "", err
		}
	}

	tmpRepo, err := gogit.Init(storer, fs)
	if err != nil {
		return "", err
	}
	wt, err := tmpRepo.Worktree()
	if err != nil {
		return "", err
	}
	// Stage the resulting tree.
	if err := stageAll(wt, fs, ""); err != nil {
		return "", err
	}
	when := time.Now()
	newSHA, err := wt.Commit(message, &gogit.CommitOptions{
		Author:    &object.Signature{Name: authorName, Email: authorEmail, When: when},
		Committer: &object.Signature{Name: authorName, Email: authorEmail, When: when},
		Parents:   []plumbing.Hash{parent.Hash},
	})
	if err != nil {
		return "", fmt.Errorf("commit: %w", err)
	}
	if err := copyObjects(storer, repo); err != nil {
		return "", err
	}
	if err := repo.Storer.SetReference(plumbing.NewHashReference(branchRef, newSHA)); err != nil {
		return "", fmt.Errorf("set ref: %w", err)
	}
	return newSHA.String(), nil
}

// writeFileTree creates intermediate directories then writes the file.
func writeFileTree(fs billy.Filesystem, path string, data []byte) error {
	dir := filepath.Dir(path)
	if dir != "" && dir != "." {
		_ = fs.MkdirAll(dir, 0o755)
	}
	w, err := fs.Create(path)
	if err != nil {
		return err
	}
	if _, err := w.Write(data); err != nil {
		w.Close()
		return err
	}
	return w.Close()
}

// stageAll walks the in-memory worktree fs and stages every file.
func stageAll(wt *gogit.Worktree, fs billy.Filesystem, prefix string) error {
	entries, _ := fs.ReadDir(prefix)
	for _, e := range entries {
		full := e.Name()
		if prefix != "" {
			full = prefix + "/" + e.Name()
		}
		if e.IsDir() {
			if err := stageAll(wt, fs, full); err != nil {
				return err
			}
			continue
		}
		if _, err := wt.Add(full); err != nil {
			return err
		}
	}
	return nil
}
