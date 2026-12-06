package git

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
	"github.com/go-git/go-git/v5/plumbing/object"
)

// shadows so other files don't have to import os/exec individually
var (
	osExecCommand = exec.Command
	osGetenv      = os.Getenv
)

// FileDiff is a single file's change in a commit/range.
type FileDiff struct {
	From    string `json:"from"`   // path on the parent side ("" for added)
	To      string `json:"to"`     // path on the child side ("" for deleted)
	Action  string `json:"action"` // "added" | "modified" | "deleted" | "renamed"
	Patch   string `json:"patch"`  // unified diff text
	OldHash string `json:"old_hash"`
	NewHash string `json:"new_hash"`
}

// CommitDetail is a commit with its full message and per-file diffs against
// its first parent (or the empty tree for root commits).
type CommitDetail struct {
	Commit  Commit     `json:"commit"`
	Parents []string   `json:"parents"`
	Files   []FileDiff `json:"files"`
}

// CommitDiff returns the commit metadata and the diff against its first parent.
func (s *Service) CommitDiff(owner, name, ref string) (*CommitDetail, error) {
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
		return nil, mapErr(err)
	}
	subject, body := splitCommitMessage(commit.Message)
	out := &CommitDetail{
		Commit: Commit{
			Hash:      commit.Hash.String(),
			Author:    commit.Author.Name,
			Email:     commit.Author.Email,
			Timestamp: commit.Author.When.UTC(),
			Subject:   subject,
			Body:      body,
		},
	}
	for _, p := range commit.ParentHashes {
		out.Parents = append(out.Parents, p.String())
	}

	var parentTree *object.Tree
	if commit.NumParents() > 0 {
		parent, err := commit.Parent(0)
		if err != nil {
			return nil, err
		}
		parentTree, err = parent.Tree()
		if err != nil {
			return nil, err
		}
	}
	tree, err := commit.Tree()
	if err != nil {
		return nil, err
	}
	files, err := diffTrees(parentTree, tree)
	if err != nil {
		return nil, err
	}
	out.Files = files
	return out, nil
}

// CompareDetail is what /api/repos/{owner}/{name}/compare returns: the commit list
// (target..source) and the cumulative file diffs.
type CompareDetail struct {
	Base    string     `json:"base"`     // base ref (e.g. "main")
	Head    string     `json:"head"`     // head ref (e.g. "feature")
	BaseSHA string     `json:"base_sha"` // merge base resolved hash
	HeadSHA string     `json:"head_sha"`
	Ahead   int        `json:"ahead"`   // commits in head not in base
	Behind  int        `json:"behind"`  // commits in base not in head
	Commits []Commit   `json:"commits"` // ahead-commits, newest first
	Files   []FileDiff `json:"files"`   // cumulative diff base..head
}

// Compare computes the diff between two refs (base..head).
// Used for PR review: "what's in head that's not in base".
func (s *Service) Compare(owner, name, base, head string) (*CompareDetail, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return nil, mapErr(err)
	}
	baseH, err := resolveRef(repo, base)
	if err != nil {
		return nil, fmt.Errorf("resolve base %q: %w", base, err)
	}
	headH, err := resolveRef(repo, head)
	if err != nil {
		return nil, fmt.Errorf("resolve head %q: %w", head, err)
	}

	baseCommit, err := repo.CommitObject(baseH)
	if err != nil {
		return nil, err
	}
	headCommit, err := repo.CommitObject(headH)
	if err != nil {
		return nil, err
	}

	mergeBases, err := baseCommit.MergeBase(headCommit)
	if err != nil {
		return nil, fmt.Errorf("merge base: %w", err)
	}
	if len(mergeBases) == 0 {
		// Disjoint histories. Use empty tree as base.
		baseCommit = nil
	} else {
		baseCommit = mergeBases[0]
	}

	cd := &CompareDetail{
		Base:    base,
		Head:    head,
		HeadSHA: headH.String(),
	}
	if baseCommit != nil {
		cd.BaseSHA = baseCommit.Hash.String()
	}

	// commits in head that are not in base
	cd.Commits, cd.Ahead, err = commitsBetween(repo, headCommit, baseCommit)
	if err != nil {
		return nil, err
	}
	if baseCommit != nil {
		_, behind, err := commitsBetween(repo, baseCommit, headCommit)
		if err == nil {
			cd.Behind = behind
		}
	}

	// File diff base->head
	var baseTree *object.Tree
	if baseCommit != nil {
		baseTree, err = baseCommit.Tree()
		if err != nil {
			return nil, err
		}
	}
	headTree, err := headCommit.Tree()
	if err != nil {
		return nil, err
	}
	files, err := diffTrees(baseTree, headTree)
	if err != nil {
		return nil, err
	}
	cd.Files = files
	return cd, nil
}

// MergeFastForward attempts to update target ref to point at source's commit.
// Returns ErrNotFastForward if it's not a strict fast-forward.
var ErrNotFastForward = errors.New("git: not a fast-forward merge")
var ErrMergeConflict = errors.New("git: merge conflict")

func (s *Service) MergeFastForward(owner, name, source, target string, publish ...RefPublisher) (string, error) {
	return s.mergeFastForward(owner, name, source, target, nil, publish...)
}

func (s *Service) mergeFastForward(owner, name, source, target string, check MergeCheck, publish ...RefPublisher) (string, error) {
	path := s.Path(owner, name)
	repo, err := gogit.PlainOpen(path)
	if err != nil {
		return "", mapErr(err)
	}
	srcRef, err := resolveRef(repo, source)
	if err != nil {
		return "", fmt.Errorf("source: %w", err)
	}
	tgtRef, err := resolveRef(repo, target)
	if err != nil {
		return "", fmt.Errorf("target: %w", err)
	}
	srcCommit, err := repo.CommitObject(srcRef)
	if err != nil {
		return "", err
	}
	tgtCommit, err := repo.CommitObject(tgtRef)
	if err != nil {
		return "", err
	}
	isAncestor, err := tgtCommit.IsAncestor(srcCommit)
	if err != nil {
		return "", err
	}
	if !isAncestor {
		return "", ErrNotFastForward
	}
	branchRef := plumbing.NewBranchReferenceName(target)
	update := RefUpdate{Name: branchRef.String(), Before: tgtRef.String(), After: srcRef.String()}
	if check != nil {
		if err := check(update.Before, srcRef.String(), update.After); err != nil {
			return "", err
		}
		update.VerifyRef = mergeSourceRef(repo, source)
		if update.VerifyRef != "" {
			update.VerifySHA = srcRef.String()
		}
	}
	if err := publishRepositoryRef(context.Background(), path, update, publish); err != nil {
		return "", fmt.Errorf("set ref: %w", err)
	}
	return srcRef.String(), nil
}

// MergeStyle determines how a PR is merged.
type MergeStyle string

const (
	MergeFFOnly MergeStyle = "ff"
	MergeSquash MergeStyle = "squash"
	MergeRebase MergeStyle = "rebase" // rebases source onto target, then FF target
)

// MergeCheck evaluates immutable snapshots before the merge updates a branch.
type MergeCheck func(target, source, result string) error

// Merge computes the merge in a temporary worktree and publishes its target
// with a compare-and-swap against the original target commit.
//
// Returns the new SHA of the target branch.
func (s *Service) Merge(owner, name, source, target string, style MergeStyle, msg, authorName, authorEmail string, publish ...RefPublisher) (string, error) {
	return s.MergeChecked(owner, name, source, target, style, msg, authorName, authorEmail, nil, publish...)
}

func (s *Service) MergeChecked(owner, name, source, target string, style MergeStyle, msg, authorName, authorEmail string,
	check MergeCheck, publish ...RefPublisher) (string, error) {
	if style == "" {
		style = MergeFFOnly
	}
	if style == MergeFFOnly {
		return s.mergeFastForward(owner, name, source, target, check, publish...)
	}
	if style != MergeSquash && style != MergeRebase {
		return "", fmt.Errorf("unknown merge style %q", style)
	}
	repoPath, err := filepath.Abs(s.Path(owner, name))
	if err != nil {
		return "", err
	}
	tmp, err := os.MkdirTemp("", "forged-merge-*")
	if err != nil {
		return "", err
	}
	defer os.RemoveAll(tmp)

	if out, err := runCmdNoEnv(tmp, "", "git", "clone", "--quiet", "-b", target, repoPath, tmp); err != nil {
		return "", fmt.Errorf("clone: %w (%s)", err, out)
	}
	targetSHA, err := runCmdNoEnv(tmp, "", "git", "rev-parse", "HEAD")
	if err != nil {
		return "", fmt.Errorf("resolve merge target: %w", err)
	}
	if authorName == "" {
		authorName = "forged"
	}
	if authorEmail == "" {
		authorEmail = "forged@localhost"
	}
	if out, err := runCmdNoEnv(tmp, "", "git", "fetch", "--quiet", "origin", source+":_src"); err != nil {
		return "", fmt.Errorf("fetch source: %w (%s)", err, out)
	}
	sourceSHA, err := runCmdNoEnv(tmp, "", "git", "rev-parse", "refs/heads/_src")
	if err != nil {
		return "", fmt.Errorf("resolve merge source: %w", err)
	}
	sourceSHA = strings.TrimSpace(sourceSHA)
	switch style {
	case MergeSquash:
		if out, err := runCmdNoEnv(tmp, "", "git", "merge", "--squash", "_src"); err != nil {
			return "", fmt.Errorf("squash merge: %w (%s)", err, conflictHint(out))
		}
		out, err := runCmdNoEnv(tmp, "",
			"git",
			"-c", "user.name="+authorName,
			"-c", "user.email="+authorEmail,
			"commit", "-m", msg)
		if err != nil {
			return "", fmt.Errorf("commit: %w (%s)", err, out)
		}
	case MergeRebase:
		// Checkout source, rebase onto target, then FF target.
		if out, err := runCmdNoEnv(tmp, "", "git", "checkout", "--quiet", "_src"); err != nil {
			return "", fmt.Errorf("checkout: %w (%s)", err, out)
		}
		if out, err := runCmdNoEnv(tmp, "", "git",
			"-c", "user.name="+authorName,
			"-c", "user.email="+authorEmail,
			"rebase", target); err != nil {
			return "", fmt.Errorf("rebase: %w (%s)", err, conflictHint(out))
		}
		// Switch back to target, fast-forward to the rebased source.
		if out, err := runCmdNoEnv(tmp, "", "git", "checkout", "--quiet", target); err != nil {
			return "", fmt.Errorf("checkout target: %w (%s)", err, out)
		}
		if out, err := runCmdNoEnv(tmp, "", "git", "merge", "--ff-only", "_src"); err != nil {
			return "", fmt.Errorf("ff merge: %w (%s)", err, out)
		}
	}
	out, err := runCmdNoEnv(tmp, "", "git", "rev-parse", "HEAD")
	if err != nil {
		return "", fmt.Errorf("rev-parse: %w (%s)", err, out)
	}
	if out, err := runCmdNoEnv(repoPath, "", "git", "fetch", "--quiet", "--no-tags", "--no-write-fetch-head", tmp, "HEAD"); err != nil {
		return "", fmt.Errorf("import merge objects: %w (%s)", err, out)
	}
	mergeSHA := strings.TrimSpace(out)
	update := RefUpdate{Name: plumbing.NewBranchReferenceName(target).String(), Before: strings.TrimSpace(targetSHA), After: mergeSHA}
	if check != nil {
		if err := check(update.Before, sourceSHA, update.After); err != nil {
			return "", err
		}
		repo, err := gogit.PlainOpen(repoPath)
		if err != nil {
			return "", err
		}
		update.VerifyRef = mergeSourceRef(repo, source)
		if update.VerifyRef != "" {
			update.VerifySHA = sourceSHA
		}
	}
	if err := publishRepositoryRef(context.Background(), repoPath, update, publish); err != nil {
		return "", err
	}
	return mergeSHA, nil
}

func mergeSourceRef(repo *gogit.Repository, source string) string {
	if strings.HasPrefix(source, "refs/heads/") || strings.HasPrefix(source, "refs/forks/") {
		return source
	}
	if plumbing.IsHash(source) || strings.HasPrefix(source, "refs/") {
		return ""
	}
	branch := plumbing.NewBranchReferenceName(source)
	if _, err := repo.Reference(branch, true); err == nil {
		return branch.String()
	}
	tag := plumbing.NewTagReferenceName(source)
	if _, err := repo.Reference(tag, true); err == nil {
		return ""
	}
	return branch.String()
}

func runCmdNoEnv(dir, _ string, name string, args ...string) (string, error) {
	cmd := osExecCommand(name, args...)
	cmd.Dir = dir
	// Empty env (preserve PATH so git's own subcommands work) — critically,
	// FORGED_INTERNAL_URL is unset so the pre-receive hook is bypassed.
	cmd.Env = []string{"PATH=" + osGetenv("PATH"), "HOME=" + osGetenv("HOME")}
	out, err := cmd.CombinedOutput()
	return string(out), err
}

func conflictHint(out string) string {
	if strings.Contains(out, "CONFLICT") {
		return out + " (merge conflict — rebase your branch and try again)"
	}
	return out
}

// IsFastForward returns true if source can be fast-forwarded onto target.
func (s *Service) IsFastForward(owner, name, source, target string) (bool, error) {
	repo, err := gogit.PlainOpen(s.Path(owner, name))
	if err != nil {
		return false, mapErr(err)
	}
	srcRef, err := resolveRef(repo, source)
	if err != nil {
		return false, err
	}
	tgtRef, err := resolveRef(repo, target)
	if err != nil {
		return false, err
	}
	srcCommit, err := repo.CommitObject(srcRef)
	if err != nil {
		return false, err
	}
	tgtCommit, err := repo.CommitObject(tgtRef)
	if err != nil {
		return false, err
	}
	return tgtCommit.IsAncestor(srcCommit)
}

// --- helpers ---

func commitsBetween(repo *gogit.Repository, head, exclude *object.Commit) ([]Commit, int, error) {
	excludeSet := map[plumbing.Hash]bool{}
	if exclude != nil {
		// Walk exclude's history and put hashes in the set.
		iter, err := repo.Log(&gogit.LogOptions{From: exclude.Hash})
		if err != nil {
			return nil, 0, err
		}
		_ = iter.ForEach(func(c *object.Commit) error {
			excludeSet[c.Hash] = true
			return nil
		})
		iter.Close()
	}
	iter, err := repo.Log(&gogit.LogOptions{From: head.Hash})
	if err != nil {
		return nil, 0, err
	}
	defer iter.Close()
	var out []Commit
	count := 0
	_ = iter.ForEach(func(c *object.Commit) error {
		if excludeSet[c.Hash] {
			return nil
		}
		count++
		subject, body := splitCommitMessage(c.Message)
		out = append(out, Commit{
			Hash:      c.Hash.String(),
			Author:    c.Author.Name,
			Email:     c.Author.Email,
			Timestamp: c.Author.When.UTC(),
			Subject:   subject,
			Body:      body,
		})
		return nil
	})
	return out, count, nil
}

// diffTrees produces per-file diffs from "from" to "to" using go-git's tree differ.
func diffTrees(from, to *object.Tree) ([]FileDiff, error) {
	if from == nil && to == nil {
		return nil, nil
	}
	changes, err := object.DiffTree(from, to)
	if err != nil {
		return nil, fmt.Errorf("diff tree: %w", err)
	}
	out := make([]FileDiff, 0, len(changes))
	for _, c := range changes {
		fd := FileDiff{}
		action, _ := c.Action()
		switch action.String() {
		case "Insert":
			fd.Action = "added"
			fd.To = c.To.Name
			fd.NewHash = c.To.TreeEntry.Hash.String()
		case "Delete":
			fd.Action = "deleted"
			fd.From = c.From.Name
			fd.OldHash = c.From.TreeEntry.Hash.String()
		case "Modify":
			fd.Action = "modified"
			fd.From = c.From.Name
			fd.To = c.To.Name
			fd.OldHash = c.From.TreeEntry.Hash.String()
			fd.NewHash = c.To.TreeEntry.Hash.String()
		default:
			fd.Action = strings.ToLower(action.String())
			fd.From = c.From.Name
			fd.To = c.To.Name
		}
		// Build the patch (unified diff). Skip binaries.
		if patch, err := c.Patch(); err == nil {
			fd.Patch = patch.String()
		}
		out = append(out, fd)
	}
	return out, nil
}
