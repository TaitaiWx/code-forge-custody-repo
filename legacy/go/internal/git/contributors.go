package git

import (
	"context"
	"crypto/rand"
	"errors"
	"fmt"
	"io"
	"strings"
	"time"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/object"
)

// ContributorAgg is one row in the aggregated contributor list. Email is the
// dedup key (matches GitHub semantics; users can have multiple commit emails
// but the most useful aggregate is per-email).
type ContributorAgg struct {
	Email    string
	Name     string
	Commits  int
	LastSeen time.Time
}

// AggregateContributors walks `git log <ref>` once and groups by author email.
// Bounded by `maxCommits` so a 100k-commit repo doesn't pin a CPU. The cap
// is a "good enough" sample — full re-aggregation runs in the push hook anyway.
func (s *Service) AggregateContributors(owner, name, ref string, maxCommits int) ([]ContributorAgg, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	hash, err := resolveRef(repo, ref)
	if err != nil {
		return nil, err
	}
	iter, err := repo.Log(&gogit.LogOptions{From: hash})
	if err != nil {
		return nil, err
	}
	defer iter.Close()
	if maxCommits <= 0 {
		maxCommits = 50000
	}
	agg := map[string]*ContributorAgg{}
	count := 0
	err = iter.ForEach(func(c *object.Commit) error {
		if count >= maxCommits {
			return io.EOF
		}
		count++
		key := strings.ToLower(strings.TrimSpace(c.Author.Email))
		if key == "" {
			key = strings.ToLower(strings.TrimSpace(c.Author.Name))
			if key == "" {
				return nil
			}
		}
		when := c.Author.When.UTC()
		row, ok := agg[key]
		if !ok {
			agg[key] = &ContributorAgg{
				Email:    c.Author.Email,
				Name:     c.Author.Name,
				Commits:  1,
				LastSeen: when,
			}
			return nil
		}
		row.Commits++
		if when.After(row.LastSeen) {
			row.LastSeen = when
			row.Name = c.Author.Name // refresh display name to most recent
		}
		return nil
	})
	if err != nil && !errors.Is(err, io.EOF) {
		return nil, err
	}
	out := make([]ContributorAgg, 0, len(agg))
	for _, c := range agg {
		out = append(out, *c)
	}
	return out, nil
}

// FindLicenseFile returns (path, content) of the LICENSE-like file at the
// repo root, or empty strings if none is present. Looks for the GitHub-style
// names in priority order. Caller does the SPDX detection on the content.
func (s *Service) FindLicenseFile(owner, name, ref string) (string, []byte, error) {
	candidates := []string{
		"LICENSE", "LICENSE.md", "LICENSE.txt",
		"COPYING", "COPYING.md", "COPYING.txt",
	}
	for _, p := range candidates {
		body, err := s.Blob(owner, name, ref, p)
		if err == nil {
			return p, body, nil
		}
	}
	return "", nil, nil
}

// FindFile is a convenience wrapper that swallows not-found into ("", nil).
// Used by template detection so callers don't have to special-case missing.
func (s *Service) FindFile(owner, name, ref, path string) ([]byte, bool) {
	body, err := s.Blob(owner, name, ref, path)
	if err == nil {
		return body, true
	}
	return nil, false
}

// FetchFromRepo fetches a revision from another bare repo on this server into
// the target repo under a synthetic ref reserved for PR snapshots.
// Used for cross-fork PRs: the target repo gets a stable ref it can diff/merge
// against without leaving the local filesystem.
func (s *Service) FetchFromRepo(ctx context.Context, targetOwner, targetName, srcOwner, srcName, revision, destRefName string) error {
	targetPath := s.Path(targetOwner, targetName)
	srcPath := s.Path(srcOwner, srcName)
	cmd := queueGit(ctx, targetPath, "fetch", "--no-tags", "--no-write-fetch-head", "--no-auto-gc", "--", srcPath,
		"+"+revision+":"+destRefName)
	if out, err := cmd.CombinedOutput(); err != nil {
		return fmt.Errorf("fetch %s/%s:%s into %s: %w (%s)",
			srcOwner, srcName, revision, targetName, err, strings.TrimSpace(string(out)))
	}
	return nil
}

// NewForkSnapshotRef allocates a ref specific to a pull request.
func NewForkSnapshotRef(sourceRepoID int64, branch string) string {
	return fmt.Sprintf("refs/forks/pr/%d/%s/%s", sourceRepoID, strings.ToLower(rand.Text()), branch)
}

// ForkSnapshotBranch supports PR-specific refs and the shared refs used by older PRs.
func ForkSnapshotBranch(ref string, sourceRepoID int64) (branch string, shared bool) {
	if rest, ok := strings.CutPrefix(ref, fmt.Sprintf("refs/forks/pr/%d/", sourceRepoID)); ok {
		_, branch, _ = strings.Cut(rest, "/")
	} else {
		branch, shared = strings.CutPrefix(ref, fmt.Sprintf("refs/forks/%d/", sourceRepoID))
		if !shared {
			return "", false
		}
	}
	if plumbing.NewBranchReferenceName(branch).Validate() != nil {
		return "", false
	}
	return branch, shared
}

func (s *Service) DropForkSnapshot(ctx context.Context, owner, repo, ref, head string) error {
	if !strings.HasPrefix(ref, "refs/forks/pr/") || plumbing.ReferenceName(ref).Validate() != nil || !validObjectID(head) {
		return errors.New("invalid pull request snapshot")
	}
	return queueGit(ctx, s.Path(owner, repo), "update-ref", "--no-deref", "-d", ref, head).Run()
}

// ListDir returns just the names in a directory at ref. "" if missing.
func (s *Service) ListDir(owner, name, ref, dir string) []string {
	entries, err := s.Tree(owner, name, ref, dir)
	if err != nil {
		return nil
	}
	out := make([]string, 0, len(entries))
	for _, e := range entries {
		if e.Type == "blob" {
			out = append(out, e.Name)
		}
	}
	return out
}
