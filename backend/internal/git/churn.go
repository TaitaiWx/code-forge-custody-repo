package git

import (
	"errors"
	"io"
	"sort"
	"time"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing/object"
)

// FileChurn is per-path change frequency over a window of history. It feeds
// the AI risk-files report: files that change often are where regressions
// come from, especially when they have no test counterpart.
type FileChurn struct {
	Path         string    `json:"path"`
	Commits      int       `json:"commits"`
	Authors      int       `json:"authors"`
	LastModified time.Time `json:"last_modified"`
}

// FileChurn walks history from ref (newest first) and counts, for every path touched, how many commits changed it since `since`.
// Merge commits are skipped so a merged branch is not double-counted.
// maxCommits caps the walk so a huge repo cannot stall the request.
// Returned rows are sorted by Commits desc, then Path asc.
func (s *Service) FileChurn(owner, name, ref string, since time.Time, maxCommits int) ([]FileChurn, error) {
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

	type agg struct {
		commits int
		authors map[string]struct{}
		last    time.Time
	}
	byPath := map[string]*agg{}
	walked := 0
	err = iter.ForEach(func(c *object.Commit) error {
		if maxCommits > 0 && walked >= maxCommits {
			return io.EOF
		}
		walked++
		when := c.Author.When.UTC()
		if !since.IsZero() && when.Before(since) {
			// Skip (rather than stop) so rebased history with out-of-order
			// author dates is still counted; maxCommits bounds the walk.
			return nil
		}
		if c.NumParents() > 1 {
			return nil
		}
		tree, err := c.Tree()
		if err != nil {
			return nil
		}
		var parentTree *object.Tree
		if c.NumParents() == 1 {
			parent, err := c.Parent(0)
			if err != nil {
				return nil
			}
			if parentTree, err = parent.Tree(); err != nil {
				return nil
			}
		}
		changes, err := object.DiffTree(parentTree, tree)
		if err != nil {
			return nil
		}
		for _, ch := range changes {
			p := ch.To.Name
			if p == "" {
				p = ch.From.Name
			}
			if p == "" {
				continue
			}
			a := byPath[p]
			if a == nil {
				a = &agg{authors: map[string]struct{}{}}
				byPath[p] = a
			}
			a.commits++
			a.authors[c.Author.Email] = struct{}{}
			if when.After(a.last) {
				a.last = when
			}
		}
		return nil
	})
	if err != nil && !errors.Is(err, io.EOF) {
		return nil, err
	}
	out := make([]FileChurn, 0, len(byPath))
	for p, a := range byPath {
		out = append(out, FileChurn{Path: p, Commits: a.commits, Authors: len(a.authors), LastModified: a.last})
	}
	sort.Slice(out, func(i, j int) bool {
		if out[i].Commits != out[j].Commits {
			return out[i].Commits > out[j].Commits
		}
		return out[i].Path < out[j].Path
	})
	return out, nil
}
