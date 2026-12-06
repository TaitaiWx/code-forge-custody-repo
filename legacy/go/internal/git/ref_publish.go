package git

import (
	"bufio"
	"context"
	"errors"
	"fmt"
	"os"
	"os/exec"
	"strconv"
	"strings"

	gogit "github.com/go-git/go-git/v5"
	"github.com/go-git/go-git/v5/plumbing"
)

// JournalRefConfig keeps internal receipts and merge candidates out of Git transport.
const JournalRefConfig = "transfer.hideRefs=refs/forged/"

// ForkRefReceiveConfig prevents clients from updating server-imported snapshots.
const ForkRefReceiveConfig = "receive.hideRefs=refs/forks/"

const journalRefPrefix = "refs/forged/outbox/"

// ErrRefNotPublished means an intent was recorded without a committed Git receipt.
var ErrRefNotPublished = errors.New("git ref update not confirmed")

// ErrRefChanged means the branch moved after Forge computed an update.
var ErrRefChanged = errors.New("branch changed while preparing update")

// ErrPushJournalUnavailable leaves the branch unchanged so a client can retry.
var ErrPushJournalUnavailable = errors.New("branch update journal unavailable")

type RefPublisher func(repoPath string, update RefUpdate) error

// DirectRefPublisher applies the same compare-and-swap without a push journal.
func DirectRefPublisher(ctx context.Context) RefPublisher {
	return func(path string, update RefUpdate) error {
		return writeRepositoryRef(ctx, path, update, "", nil)
	}
}

func (j *PushJournal) Publisher(ctx context.Context, repoID int64, pusher string, merge *RecordedMerge) (RefPublisher, string) {
	if j == nil {
		return nil, ""
	}
	base := newReceivedPush(repoID, pusher, nil)
	return func(repoPath string, update RefUpdate) error {
		event := base
		event.Updates = []RefUpdate{update}
		event.Prepared, event.Merge = true, merge
		file, err := writePushRecord(j.dir, event, ".ref")
		if err != nil {
			return fmt.Errorf("%w: %w", ErrPushJournalUnavailable, err)
		}
		defer file.Close()
		var hookEnv []string
		if j.executable != "" {
			if err := EnsureReferenceTransactionHook(repoPath); err != nil {
				return fmt.Errorf("%w: %w", ErrPushJournalUnavailable, err)
			}
			hookEnv = append(j.hookEnvironment(), "FORGED_REPO_ID="+strconv.FormatInt(repoID, 10), "FORGED_PUSH_RECONCILE=1")
		}
		return writeRepositoryRef(ctx, repoPath, update, journalRefPrefix+event.ID, hookEnv)
	}, base.ID
}

func publishRepositoryRef(ctx context.Context, path string, update RefUpdate, publish []RefPublisher) error {
	if len(publish) > 0 && publish[0] != nil {
		return publish[0](path, update)
	}
	return writeRepositoryRef(ctx, path, update, "", nil)
}

func writeRepositoryRef(ctx context.Context, path string, update RefUpdate, receipt string, hookEnv []string) error {
	branchOrTag := strings.HasPrefix(update.Name, "refs/heads/") || strings.HasPrefix(update.Name, "refs/tags/")
	if !branchOrTag || !validObjectID(update.Before) || !validObjectID(update.After) {
		return errors.New("invalid repository ref update")
	}
	if err := plumbing.ReferenceName(update.Name).Validate(); err != nil {
		return err
	}
	var transaction strings.Builder
	if update.VerifyRef != "" {
		sourceRef := strings.HasPrefix(update.VerifyRef, "refs/heads/") || strings.HasPrefix(update.VerifyRef, "refs/forks/")
		if update.VerifyRef == update.Name || !sourceRef ||
			!validObjectID(update.VerifySHA) || plumbing.ReferenceName(update.VerifyRef).Validate() != nil {
			return errors.New("invalid repository ref verification")
		}
		fmt.Fprintf(&transaction, "verify %s %s\n", update.VerifyRef, update.VerifySHA)
	}
	if update.Before == update.After {
		fmt.Fprintf(&transaction, "verify %s %s\n", update.Name, update.Before)
	} else if strings.Trim(update.After, "0") == "" {
		fmt.Fprintf(&transaction, "delete %s %s\n", update.Name, update.Before)
	} else {
		fmt.Fprintf(&transaction, "update %s %s %s\n", update.Name, update.After, update.Before)
	}
	if receipt != "" {
		fmt.Fprintf(&transaction, "create %s %s\n", receipt, publicationReceiptOID(update))
	}
	hooksPath := os.DevNull
	if len(hookEnv) != 0 {
		hooksPath = "hooks"
	}
	cmd := exec.CommandContext(ctx, "git", "-c", "core.hooksPath="+hooksPath, "--git-dir", ".", "update-ref", "--no-deref", "--stdin")
	cmd.Dir = path
	cmd.Env = append(cmd.Environ(), hookEnv...)
	cmd.Stdin = strings.NewReader(transaction.String())
	write := func() error {
		out, err := cmd.CombinedOutput()
		if err == nil {
			if update.UpdateHead {
				repo, err := gogit.PlainOpen(path)
				if err != nil {
					return fmt.Errorf("open repository to set HEAD: %w", err)
				}
				return repo.Storer.SetReference(plumbing.NewSymbolicReference(plumbing.HEAD, plumbing.ReferenceName(update.Name)))
			}
			return nil
		}
		old, lookupErr := readGitRef(path, update.Name)
		if lookupErr == nil && old != update.Before {
			return ErrRefChanged
		}
		if update.VerifyRef != "" {
			source, lookupErr := readGitRef(path, update.VerifyRef)
			if lookupErr == nil && source != update.VerifySHA {
				return ErrRefChanged
			}
		}
		return fmt.Errorf("update ref: %w (%s)", err, strings.TrimSpace(string(out)))
	}
	if update.fork != nil {
		if update.fork.guard != nil {
			return update.fork.guard(ctx, func() error { return update.fork.withLock(ctx, write) })
		}
		return update.fork.withLock(ctx, write)
	}
	return write()
}

type verifiedBranch struct {
	path  string
	ref   plumbing.ReferenceName
	sha   string
	guard func(context.Context, func() error) error
}

// withLock prepares a verify-only Git transaction in the source repo. Ending
// the session aborts it and releases the ref lock without writing the branch.
func (v verifiedBranch) withLock(ctx context.Context, action func() error) error {
	if err := v.ref.Validate(); err != nil || !validObjectID(v.sha) {
		return errors.New("invalid fork branch verification")
	}
	cmd := queueGit(context.WithoutCancel(ctx), v.path, "update-ref", "--no-deref", "--stdin")
	input, err := cmd.StdinPipe()
	if err != nil {
		return err
	}
	defer input.Close()
	output, err := cmd.StdoutPipe()
	if err != nil {
		return err
	}
	if err := cmd.Start(); err != nil {
		return err
	}
	stopAbort := context.AfterFunc(ctx, func() { _ = input.Close() })
	defer stopAbort()
	defer func() {
		_ = input.Close()
		_ = cmd.Wait()
	}()
	if _, err := fmt.Fprintf(input, "start\nverify %s %s\nprepare\n", v.ref, v.sha); err != nil {
		return err
	}
	scanner := bufio.NewScanner(output)
	if !scanner.Scan() || scanner.Text() != "start: ok" || !scanner.Scan() || scanner.Text() != "prepare: ok" {
		if ctx.Err() != nil {
			return ctx.Err()
		}
		if head, err := readGitRef(v.path, v.ref.String()); err == nil && head != v.sha {
			return ErrRefChanged
		}
		if err := scanner.Err(); err != nil {
			return fmt.Errorf("verify fork branch: %w", err)
		}
		return errors.New("could not prepare fork branch verification")
	}
	if !stopAbort() || ctx.Err() != nil {
		return ctx.Err()
	}
	return action()
}

func publicationReceiptOID(update RefUpdate) string {
	if strings.Trim(update.After, "0") == "" {
		return update.Before
	}
	return update.After
}

func readGitRef(path, ref string) (string, error) {
	repo, err := gogit.PlainOpen(path)
	if err != nil {
		return "", mapErr(err)
	}
	value, err := repo.Reference(plumbing.ReferenceName(ref), false)
	if errors.Is(err, plumbing.ErrReferenceNotFound) {
		return plumbing.ZeroHash.String(), nil
	}
	if err != nil {
		return "", err
	}
	return value.Hash().String(), nil
}

func (s *Service) ConfirmPublishedRef(owner, repo string, event ReceivedPush) error {
	if !event.Prepared || len(event.Updates) != 1 {
		return errors.New("invalid ref publication record")
	}
	got, err := readGitRef(s.Path(owner, repo), journalRefPrefix+event.ID)
	if errors.Is(err, ErrNotFound) || (err == nil && got != publicationReceiptOID(event.Updates[0])) {
		return ErrRefNotPublished
	}
	return err
}

func (s *Service) DropPublicationReceipt(ctx context.Context, owner, repo string, event ReceivedPush) error {
	cmd := exec.CommandContext(ctx, "git", "-c", "core.hooksPath="+os.DevNull, "--git-dir", s.Path(owner, repo),
		"update-ref", "--no-deref", "-d", journalRefPrefix+event.ID, publicationReceiptOID(event.Updates[0]))
	if out, err := cmd.CombinedOutput(); err != nil {
		return fmt.Errorf("delete ref publication receipt: %w (%s)", err, strings.TrimSpace(string(out)))
	}
	return nil
}
