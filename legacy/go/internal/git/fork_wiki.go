package git

import (
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"

	"github.com/go-git/go-billy/v5/memfs"
	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/object"
	"github.com/go-git/go-git/v5/storage/memory"
)

// CloneBareTo creates a new bare repo at <reposDir>/<dstOwner>/<dstName>.git
// by cloning from the source bare repo. Used for forks.
func (s *Service) CloneBareTo(srcOwner, srcName, dstOwner, dstName string) (string, error) {
	srcPath := s.Path(srcOwner, srcName)
	dstPath := s.Path(dstOwner, dstName)
	if _, err := os.Stat(srcPath); err != nil {
		return "", mapErr(err)
	}
	if _, err := os.Stat(dstPath); err == nil {
		return "", fmt.Errorf("destination already exists")
	}
	if err := os.MkdirAll(filepath.Dir(dstPath), 0o755); err != nil {
		return "", err
	}
	out, err := exec.Command("git", "clone", "--bare", "--quiet", srcPath, dstPath).CombinedOutput()
	if err != nil {
		return "", fmt.Errorf("git clone --bare: %w (%s)", err, string(out))
	}
	if err := s.WriteReceiveHooks(dstPath); err != nil {
		return "", err
	}
	return dstPath, nil
}

// --- Wiki ---
//
// A wiki is a separate bare repo at <reposDir>/<owner>/<name>.wiki.git.
// Pages are committed by writing to an in-memory worktree, then pushing to the bare repo.

func (s *Service) WikiPath(owner, name string) string {
	return filepath.Join(s.root, owner, name+".wiki.git")
}

func (s *Service) WikiInit(owner, name string) error {
	path := s.WikiPath(owner, name)
	if _, err := os.Stat(path); err == nil {
		return nil
	}
	if err := os.MkdirAll(filepath.Dir(path), 0o755); err != nil {
		return err
	}
	repo, err := gogit.PlainInit(path, true)
	if err != nil {
		return err
	}
	headRef := plumbing.NewSymbolicReference(plumbing.HEAD, plumbing.NewBranchReferenceName("main"))
	return repo.Storer.SetReference(headRef)
}

// WikiPage represents a single Markdown page in the wiki.
type WikiPage struct {
	Name      string `json:"name"`       // "Home", "Contributing", etc.
	UpdatedAt string `json:"updated_at"` // last commit timestamp on this file
	UpdatedBy string `json:"updated_by"` // last commit author name
}

// ListWikiPages returns all .md files in the wiki at HEAD.
func (s *Service) ListWikiPages(owner, name string) ([]WikiPage, error) {
	repo, err := gogit.PlainOpen(s.WikiPath(owner, name))
	if err != nil {
		if errors.Is(err, gogit.ErrRepositoryNotExists) {
			return []WikiPage{}, nil
		}
		return nil, mapErr(err)
	}
	head, err := repo.Head()
	if err != nil {
		if errors.Is(err, plumbing.ErrReferenceNotFound) {
			return []WikiPage{}, nil
		}
		return nil, err
	}
	commit, err := repo.CommitObject(head.Hash())
	if err != nil {
		return nil, err
	}
	tree, err := commit.Tree()
	if err != nil {
		return nil, err
	}
	var pages []WikiPage
	err = tree.Files().ForEach(func(f *object.File) error {
		if !strings.HasSuffix(f.Name, ".md") {
			return nil
		}
		page := WikiPage{Name: strings.TrimSuffix(f.Name, ".md")}
		// Walk log for last commit on this file (small repos: ok).
		iter, err := repo.Log(&gogit.LogOptions{From: head.Hash(), FileName: &f.Name})
		if err == nil {
			if c, err := iter.Next(); err == nil {
				page.UpdatedAt = c.Author.When.UTC().Format(time.RFC3339Nano)
				page.UpdatedBy = c.Author.Name
			}
			iter.Close()
		}
		pages = append(pages, page)
		return nil
	})
	return pages, err
}

// ReadWikiPage returns the markdown content of a wiki page at HEAD.
func (s *Service) ReadWikiPage(owner, name, page string) (string, error) {
	repo, err := gogit.PlainOpen(s.WikiPath(owner, name))
	if err != nil {
		return "", mapErr(err)
	}
	head, err := repo.Head()
	if err != nil {
		return "", mapErr(err)
	}
	commit, err := repo.CommitObject(head.Hash())
	if err != nil {
		return "", err
	}
	tree, err := commit.Tree()
	if err != nil {
		return "", err
	}
	file, err := tree.File(page + ".md")
	if err != nil {
		return "", mapErr(err)
	}
	return file.Contents()
}

// WriteWikiPage commits a new version of the page (or creates it) and updates HEAD.
func (s *Service) WriteWikiPage(owner, name, page, content, authorName, authorEmail, message string) (string, error) {
	if !validPageName(page) {
		return "", fmt.Errorf("invalid page name")
	}
	if err := s.WikiInit(owner, name); err != nil {
		return "", err
	}
	bare := s.WikiPath(owner, name)

	// In-memory worktree backed by the bare repo's storage.
	repo, err := gogit.PlainOpen(bare)
	if err != nil {
		return "", err
	}

	// Build a new tree by reading the existing one and overlaying the page.
	headRef, _ := repo.Head()
	var parents []plumbing.Hash
	storer := memory.NewStorage()
	fs := memfs.New()
	// Copy existing files into memory worktree if HEAD exists.
	if headRef != nil && !headRef.Hash().IsZero() {
		oldCommit, err := repo.CommitObject(headRef.Hash())
		if err == nil {
			oldTree, _ := oldCommit.Tree()
			_ = oldTree.Files().ForEach(func(f *object.File) error {
				w, err := fs.Create(f.Name)
				if err != nil {
					return nil
				}
				rc, err := f.Reader()
				if err != nil {
					w.Close()
					return nil
				}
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
				w.Close()
				return nil
			})
			if err := stageParentCommit(repo, storer, oldCommit.Hash); err != nil {
				return "", err
			}
			parents = []plumbing.Hash{oldCommit.Hash}
		}
	}

	// Write the page.
	pf, err := fs.Create(page + ".md")
	if err != nil {
		return "", err
	}
	if _, err := pf.Write([]byte(content)); err != nil {
		pf.Close()
		return "", err
	}
	pf.Close()

	// Build the commit in temporary storage before publishing it to the bare repo.
	tmpRepo, err := gogit.Init(storer, fs)
	if err != nil {
		return "", err
	}
	wt, err := tmpRepo.Worktree()
	if err != nil {
		return "", err
	}
	// Stage every file in the worktree so the resulting tree includes prior pages.
	files, _ := fs.ReadDir(".")
	for _, f := range files {
		if !f.IsDir() {
			if _, err := wt.Add(f.Name()); err != nil {
				return "", fmt.Errorf("add %s: %w", f.Name(), err)
			}
		}
	}
	if message == "" {
		message = "Update " + page
	}
	when := time.Now()
	commitOpts := &gogit.CommitOptions{
		Author:            &object.Signature{Name: authorName, Email: authorEmail, When: when},
		Committer:         &object.Signature{Name: authorName, Email: authorEmail, When: when},
		Parents:           parents,
		AllowEmptyCommits: true,
	}
	newSHA, err := wt.Commit(message, commitOpts)
	if err != nil {
		return "", fmt.Errorf("commit: %w", err)
	}
	// Copy objects from the in-memory storer to the bare storer.
	if err := copyObjects(storer, repo); err != nil {
		return "", fmt.Errorf("copy objects: %w", err)
	}
	// Update HEAD/main on the bare repo.
	branchRef := plumbing.NewBranchReferenceName("main")
	if err := repo.Storer.SetReference(plumbing.NewHashReference(branchRef, newSHA)); err != nil {
		return "", fmt.Errorf("set ref: %w", err)
	}
	headSym := plumbing.NewSymbolicReference(plumbing.HEAD, branchRef)
	_ = repo.Storer.SetReference(headSym)
	return newSHA.String(), nil
}

// DeleteWikiPage removes a page and commits the deletion.
func (s *Service) DeleteWikiPage(owner, name, page, authorName, authorEmail string) error {
	if !validPageName(page) {
		return fmt.Errorf("invalid page name")
	}
	bare := s.WikiPath(owner, name)
	repo, err := gogit.PlainOpen(bare)
	if err != nil {
		return mapErr(err)
	}
	headRef, _ := repo.Head()
	if headRef == nil || headRef.Hash().IsZero() {
		return fmt.Errorf("wiki has no commits")
	}

	storer := memory.NewStorage()
	fs := memfs.New()
	oldCommit, err := repo.CommitObject(headRef.Hash())
	if err != nil {
		return err
	}
	if err := stageParentCommit(repo, storer, oldCommit.Hash); err != nil {
		return err
	}
	oldTree, _ := oldCommit.Tree()
	target := page + ".md"
	_ = oldTree.Files().ForEach(func(f *object.File) error {
		if f.Name == target {
			return nil // skip = delete
		}
		w, err := fs.Create(f.Name)
		if err != nil {
			return nil
		}
		rc, _ := f.Reader()
		if rc != nil {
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

	tmpRepo, err := gogit.Init(storer, fs)
	if err != nil {
		return err
	}
	wt, err := tmpRepo.Worktree()
	if err != nil {
		return err
	}
	files, _ := fs.ReadDir(".")
	for _, f := range files {
		if !f.IsDir() {
			_, _ = wt.Add(f.Name())
		}
	}
	when := time.Now()
	newSHA, err := wt.Commit("Delete "+page, &gogit.CommitOptions{
		Author:            &object.Signature{Name: authorName, Email: authorEmail, When: when},
		Committer:         &object.Signature{Name: authorName, Email: authorEmail, When: when},
		Parents:           []plumbing.Hash{oldCommit.Hash},
		AllowEmptyCommits: true,
	})
	if err != nil {
		return err
	}
	if err := copyObjects(storer, repo); err != nil {
		return err
	}
	branchRef := plumbing.NewBranchReferenceName("main")
	return repo.Storer.SetReference(plumbing.NewHashReference(branchRef, newSHA))
}

func validPageName(name string) bool {
	if name == "" || len(name) > 128 {
		return false
	}
	for _, c := range name {
		switch {
		case c >= 'a' && c <= 'z', c >= 'A' && c <= 'Z', c >= '0' && c <= '9':
		case c == '-' || c == '_' || c == ' ':
		default:
			return false
		}
	}
	return true
}

// copyObjects walks every object in src and writes it into dst's storer.
func copyObjects(srcStore *memory.Storage, dstRepo *gogit.Repository) error {
	iter, err := srcStore.IterEncodedObjects(plumbing.AnyObject)
	if err != nil {
		return err
	}
	return iter.ForEach(func(obj plumbing.EncodedObject) error {
		_, err := dstRepo.Storer.SetEncodedObject(obj)
		return err
	})
}
