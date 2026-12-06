package git

import (
	"context"
	"errors"
	"strings"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
)

var (
	ErrInvalidTagName   = errors.New("invalid tag name")
	ErrInvalidTagObject = errors.New("invalid tag object ID")
)

func (s *Service) CreateTag(ctx context.Context, owner, repoName, tag, target string, publish ...RefPublisher) (Tag, error) {
	ref := plumbing.NewTagReferenceName(tag)
	if tag == "" || ref.Validate() != nil {
		return Tag{}, ErrInvalidTagName
	}
	path := s.Path(owner, repoName)
	repo, err := gogit.PlainOpen(path)
	if err != nil {
		return Tag{}, mapErr(err)
	}
	hash, err := resolveTagTarget(repo, target)
	if err != nil {
		return Tag{}, err
	}
	update := RefUpdate{Name: ref.String(), Before: plumbing.ZeroHash.String(), After: hash.String()}
	if err := publishRepositoryRef(ctx, path, update, publish); err != nil {
		return Tag{}, err
	}
	return Tag{Name: tag, Commit: hash.String(), ObjectID: hash.String()}, nil
}

func resolveTagTarget(repo *gogit.Repository, target string) (plumbing.Hash, error) {
	var hash plumbing.Hash
	if strings.HasPrefix(target, "refs/heads/") || strings.HasPrefix(target, "refs/tags/") {
		ref, err := repo.Reference(plumbing.ReferenceName(target), true)
		if err != nil {
			return plumbing.ZeroHash, mapErr(err)
		}
		hash = ref.Hash()
	} else {
		var err error
		hash, err = resolveRef(repo, target)
		if err != nil {
			return plumbing.ZeroHash, err
		}
	}
	return peelTagCommit(repo, hash)
}

// ResolveTagCommit peels the exact tag object in a push event even if the tag
// ref has subsequently changed.
func (s *Service) ResolveTagCommit(owner, name, objectID string) (string, error) {
	if !plumbing.IsHash(objectID) {
		return "", ErrNotFound
	}
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return "", mapErr(err)
	}
	hash, err := peelTagCommit(repo, plumbing.NewHash(objectID))
	return hash.String(), err
}

func peelTagCommit(repo *gogit.Repository, hash plumbing.Hash) (plumbing.Hash, error) {
	seen := map[plumbing.Hash]bool{}
	for !seen[hash] {
		seen[hash] = true
		object, err := repo.Storer.EncodedObject(plumbing.AnyObject, hash)
		if errors.Is(err, plumbing.ErrObjectNotFound) {
			return plumbing.ZeroHash, ErrNotFound
		}
		if err != nil {
			return plumbing.ZeroHash, err
		}
		switch object.Type() {
		case plumbing.CommitObject:
			return hash, nil
		case plumbing.TagObject:
			tag, err := repo.TagObject(hash)
			if err != nil {
				return plumbing.ZeroHash, err
			}
			hash = tag.Target
		default:
			return plumbing.ZeroHash, ErrNotFound
		}
	}
	return plumbing.ZeroHash, ErrNotFound
}
func (s *Service) DeleteTag(ctx context.Context, owner, repo, tag, expected string, publish ...RefPublisher) error {
	ref := plumbing.NewTagReferenceName(tag)
	if tag == "" || ref.Validate() != nil {
		return ErrInvalidTagName
	}
	if !validObjectID(expected) || strings.Trim(expected, "0") == "" {
		return ErrInvalidTagObject
	}
	path := s.Path(owner, repo)
	current, err := readGitRef(path, ref.String())
	if err != nil {
		return err
	}
	if current == plumbing.ZeroHash.String() {
		return ErrNotFound
	}
	if current != expected {
		return ErrRefChanged
	}
	return publishRepositoryRef(ctx, path, RefUpdate{Name: ref.String(), Before: expected, After: plumbing.ZeroHash.String()}, publish)
}
