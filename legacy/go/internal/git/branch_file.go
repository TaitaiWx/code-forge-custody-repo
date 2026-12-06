package git

import (
	"errors"
	"io"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/filemode"
	"github.com/go-git/go-git/v5/plumbing/object"
)

var ErrUnusableBranchFile = errors.New("git: branch file must be a regular file within the size limit")

// ReadBranchFile reads a bounded regular file from a single pinned commit on
// a local branch. The returned revision remains valid if the branch advances.
func (s *Service) ReadBranchFile(owner, name, branch, path string, maxBytes int64) ([]byte, string, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, "", mapErr(err)
	}
	ref, err := repo.Reference(plumbing.NewBranchReferenceName(branch), true)
	if err != nil {
		return nil, "", mapErr(err)
	}
	revision := ref.Hash().String()
	data, err := readRevisionFile(repo, ref.Hash(), path, maxBytes)
	return data, revision, err
}

// ReadRevisionFile reads a bounded regular file from an immutable commit or tree.
func (s *Service) ReadRevisionFile(owner, name, revision, path string, maxBytes int64) ([]byte, error) {
	if !plumbing.IsHash(revision) {
		return nil, errors.New("invalid revision hash")
	}
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, err
	}
	return readRevisionFile(repo, plumbing.NewHash(revision), path, maxBytes)
}

func readRevisionFile(repo *gogit.Repository, hash plumbing.Hash, path string, maxBytes int64) ([]byte, error) {
	tree, err := revisionTree(repo, hash)
	if err != nil {
		return nil, err
	}
	entry, err := tree.FindEntry(path)
	if errors.Is(err, object.ErrEntryNotFound) {
		return nil, ErrNotFound
	}
	if err != nil {
		return nil, mapErr(err)
	}
	if !entry.Mode.IsRegular() && entry.Mode != filemode.Executable {
		return nil, ErrUnusableBranchFile
	}
	blob, err := repo.BlobObject(entry.Hash)
	if err != nil {
		return nil, err
	}
	if blob.Size > maxBytes {
		return nil, ErrUnusableBranchFile
	}
	reader, err := blob.Reader()
	if err != nil {
		return nil, err
	}
	defer reader.Close()
	data, err := io.ReadAll(io.LimitReader(reader, maxBytes+1))
	if int64(len(data)) > maxBytes {
		return nil, ErrUnusableBranchFile
	}
	return data, err
}

func revisionTree(repo *gogit.Repository, hash plumbing.Hash) (*object.Tree, error) {
	revision, err := repo.Object(plumbing.AnyObject, hash)
	if err != nil {
		return nil, err
	}
	switch v := revision.(type) {
	case *object.Commit:
		return v.Tree()
	case *object.Tree:
		return v, nil
	default:
		return nil, errors.New("expected a commit or tree")
	}
}
