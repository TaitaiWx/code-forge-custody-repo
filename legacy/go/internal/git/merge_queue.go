package git

import (
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"path/filepath"
	"strconv"
	"strings"
	"time"

	"github.com/go-git/go-git/v5/plumbing"
	"golang.org/x/sys/unix"
)

const mergeQueueRefPrefix = "refs/forged/merge-queue/"

// TryLockMergeQueue serializes work for a repository across Forge replicas
// attached to the shared Git volume. The lock stays put across repo transfers.
func (s *Service) TryLockMergeQueue(repoID int64) (*os.File, error) {
	return tryFileLock(filepath.Join(s.root, ".forged-merge-queue", strconv.FormatInt(repoID, 10)), unix.LOCK_EX)
}

func (s *Service) TryLockSecretHistory(repoID int64) (*os.File, error) {
	return tryFileLock(filepath.Join(s.root, ".forged-secret-history", strconv.FormatInt(repoID, 10)), unix.LOCK_EX)
}

func tryFileLock(path string, mode int) (*os.File, error) {
	if err := os.MkdirAll(filepath.Dir(path), 0o700); err != nil {
		return nil, err
	}
	file, err := os.OpenFile(path, os.O_CREATE|os.O_RDWR|unix.O_NOFOLLOW, 0o600)
	if err != nil {
		return nil, err
	}
	if err := unix.Flock(int(file.Fd()), mode|unix.LOCK_NB); err != nil {
		_ = file.Close()
		if errors.Is(err, unix.EWOULDBLOCK) {
			return nil, nil
		}
		return nil, err
	}
	return file, nil
}

func (s *Service) LockMergeQueue(ctx context.Context, repoID int64) (*os.File, error) {
	return waitForFileLock(ctx, filepath.Join(s.root, ".forged-merge-queue", strconv.FormatInt(repoID, 10)), unix.LOCK_EX)
}

// LockGroupApprovals coordinates policy edits with publication on the shared
// Git volume. All groups under the same root use the same lock file.
func (s *Service) LockGroupApprovals(ctx context.Context, rootID int64, edit bool) (*os.File, error) {
	mode := unix.LOCK_SH
	if edit {
		mode = unix.LOCK_EX
	}
	return waitForFileLock(ctx, filepath.Join(s.root, ".forged-org-approvals", strconv.FormatInt(rootID, 10)), mode)
}

// LockRepositoryLocation keeps the namespace stable for concurrent receivers
// while transfers use the same lock exclusively.
func (s *Service) LockRepositoryLocation(ctx context.Context, repoID int64, transfer bool) (*os.File, error) {
	mode := unix.LOCK_SH
	if transfer {
		mode = unix.LOCK_EX
	}
	return waitForFileLock(ctx, filepath.Join(s.root, ".forged-repo-locations", strconv.FormatInt(repoID, 10)), mode)
}

func (s *Service) TryLockPushMirror(id int64) (*os.File, error) {
	return tryFileLock(filepath.Join(s.root, ".forged-push-mirrors", strconv.FormatInt(id, 10)), unix.LOCK_EX)
}

func (s *Service) LockPushMirror(ctx context.Context, id int64) (*os.File, error) {
	return waitForFileLock(ctx, filepath.Join(s.root, ".forged-push-mirrors", strconv.FormatInt(id, 10)), unix.LOCK_EX)
}

// LockPersonalMirrors fences in-flight mirrors when their owner is deactivated.
func (s *Service) LockPersonalMirrors(ctx context.Context, userID int64, deactivate bool) (*os.File, error) {
	mode := unix.LOCK_SH
	if deactivate {
		mode = unix.LOCK_EX
	}
	return waitForFileLock(ctx, filepath.Join(s.root, ".forged-personal-mirrors", strconv.FormatInt(userID, 10)), mode)
}

func waitForFileLock(ctx context.Context, path string, mode int) (*os.File, error) {
	interval := time.NewTicker(50 * time.Millisecond)
	defer interval.Stop()
	for {
		file, err := tryFileLock(path, mode)
		if file != nil || err != nil {
			return file, err
		}
		select {
		case <-ctx.Done():
			return nil, ctx.Err()
		case <-interval.C:
		}
	}
}

// CheckMergeQueueSupport verifies that this Git supports the merge operation.
func (s *Service) CheckMergeQueueSupport(ctx context.Context, owner, repo, base string) error {
	_, err := s.PreviewMergeTree(ctx, owner, repo, base, base)
	return err
}

// PreviewMergeTree calculates the merge result without updating any reference.
func (s *Service) PreviewMergeTree(ctx context.Context, owner, repo, base, head string) (string, error) {
	if !validObjectID(base) || !validObjectID(head) {
		return "", errors.New("invalid merge candidate revisions")
	}
	treeCmd := queueGit(ctx, s.Path(owner, repo), "merge-tree", "--write-tree", base, head)
	out, err := treeCmd.CombinedOutput()
	if err != nil {
		var exit *exec.ExitError
		if errors.As(err, &exit) && exit.ExitCode() == 1 {
			return "", ErrMergeConflict
		}
		return "", fmt.Errorf("merge-tree: %w (%s)", err, strings.TrimSpace(string(out)))
	}
	tree := strings.TrimSpace(string(out))
	if !validObjectID(tree) {
		return "", errors.New("merge-tree did not return a tree")
	}
	return tree, nil
}

// PrepareMergeCandidate writes a two-parent commit without moving a branch.
func (s *Service) PrepareMergeCandidate(ctx context.Context, owner, repo, base, head, author, email, message string, at time.Time) (string, error) {
	tree, err := s.PreviewMergeTree(ctx, owner, repo, base, head)
	if err != nil {
		return "", err
	}
	if email == "" {
		email = author + "@users.noreply.localhost"
	}
	commit := queueGit(ctx, s.Path(owner, repo), "commit-tree", tree, "-p", base, "-p", head)
	date := at.UTC().Format(time.RFC3339)
	commit.Env = append(commit.Env, "GIT_AUTHOR_NAME="+author, "GIT_AUTHOR_EMAIL="+email, "GIT_AUTHOR_DATE="+date,
		"GIT_COMMITTER_NAME=Forge", "GIT_COMMITTER_EMAIL=forged@localhost", "GIT_COMMITTER_DATE="+date)
	commit.Stdin = strings.NewReader(message)
	out, err := commit.CombinedOutput()
	if err != nil {
		return "", fmt.Errorf("commit-tree: %w (%s)", err, strings.TrimSpace(string(out)))
	}
	return strings.TrimSpace(string(out)), nil
}

func queueGit(ctx context.Context, path string, args ...string) *exec.Cmd {
	cmd := exec.CommandContext(ctx, "git", append([]string{"-c", "core.hooksPath=" + os.DevNull, "--git-dir", path}, args...)...)
	cmd.Env = append(cmd.Environ(), "GIT_CONFIG_GLOBAL="+os.DevNull, "GIT_CONFIG_NOSYSTEM=1")
	return cmd
}

func (s *Service) PinMergeCandidate(ctx context.Context, owner, repo string, id int64, sha string) error {
	if !validObjectID(sha) {
		return errors.New("invalid merge candidate")
	}
	return s.updateMergeCandidateRef(ctx, owner, repo, mergeQueueRefPrefix+strconv.FormatInt(id, 10), sha)
}

func (s *Service) DropMergeCandidate(ctx context.Context, owner, repo string, id int64) error {
	return s.updateMergeCandidateRef(ctx, owner, repo, "-d", mergeQueueRefPrefix+strconv.FormatInt(id, 10))
}

func (s *Service) updateMergeCandidateRef(ctx context.Context, owner, repo string, args ...string) error {
	cmd := queueGit(ctx, s.Path(owner, repo), append([]string{"update-ref", "--no-deref"}, args...)...)
	if out, err := cmd.CombinedOutput(); err != nil {
		return fmt.Errorf("update merge candidate ref: %w (%s)", err, strings.TrimSpace(string(out)))
	}
	return nil
}

// PublishMergeCandidate advances the target using the very commit tested by CI.
// Git validates both branch tips atomically with the publication receipt.
func (s *Service) PublishMergeCandidate(ctx context.Context, owner, repo, source, target, head, base, candidate string, fork *ForkBranch, publish RefPublisher) error {
	path := s.Path(owner, repo)
	update := RefUpdate{
		Name: plumbing.NewBranchReferenceName(target).String(), Before: base, After: candidate,
		VerifyRef: plumbing.NewBranchReferenceName(source).String(), VerifySHA: head,
	}
	if fork != nil {
		update.VerifyRef = source
		publish = s.GuardForkPublication(ctx, source, head, fork, publish)
	}
	return publishRepositoryRef(ctx, path, update, []RefPublisher{publish})
}

// GuardForkPublication verifies the fork branch alongside the imported snapshot
// during a journaled target update.
func (s *Service) GuardForkPublication(ctx context.Context, source, head string, fork *ForkBranch, publish RefPublisher) RefPublisher {
	return func(path string, update RefUpdate) error {
		forkPath, err := filepath.Abs(s.Path(fork.Owner, fork.Repo))
		if err != nil {
			return err
		}
		targetPath, err := filepath.Abs(path)
		if err != nil {
			return err
		}
		if forkPath == targetPath || !strings.HasPrefix(source, "refs/forks/") ||
			update.VerifyRef != source || update.VerifySHA != head {
			return ErrRefChanged
		}
		update.fork = &verifiedBranch{
			path: forkPath, ref: plumbing.NewBranchReferenceName(fork.Branch), sha: head, guard: fork.GuardPublication,
		}
		return publishRepositoryRef(ctx, path, update, []RefPublisher{publish})
	}
}

type ForkBranch struct {
	Owner            string
	Repo             string
	Branch           string
	GuardPublication func(context.Context, func() error) error
}
