package git

import (
	"bufio"
	"context"
	"crypto/sha256"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"os"
	"os/exec"
	"path/filepath"
	"strings"
	"time"

	"github.com/go-git/go-git/v5/plumbing"
	"golang.org/x/sys/unix"
)

const referenceTransactionHook = `#!/bin/sh
if [ -z "$FORGED_REF_JOURNAL" ] || [ -z "$FORGED_REF_EXECUTABLE" ] || [ -z "$FORGED_REPO_ID" ]; then
  exit 0
fi
case "$1" in prepared|committed|aborted) ;; *) exit 0 ;; esac
if [ "$FORGED_PUSH_RECONCILE" = 1 ] && [ "$1" != prepared ]; then
  exit 0
fi
if [ "$FORGED_PUSH_RECONCILE" != 1 ] && [ -z "$FORGED_PUSH_RECEIVE_ID" ]; then
  exit 0
fi
exec "$FORGED_REF_EXECUTABLE" git-record-ref-transaction "$1"
`

const pendingRefSuffix = ".txn"

type pendingRef struct {
	ReceivedPush
	ReceiveID string
}

// CheckReceiveGit verifies that the local Git supports reference transactions.
func CheckReceiveGit() error {
	out, err := exec.Command("git", "--version").Output()
	if err != nil {
		return fmt.Errorf("Git 2.29 or newer is required for push journaling: %w", err)
	}
	var major, minor int
	version := strings.TrimSpace(string(out))
	if count, _ := fmt.Sscanf(version, "git version %d.%d", &major, &minor); count != 2 || major < 2 || (major == 2 && minor < 29) {
		return fmt.Errorf("Git 2.29 or newer is required for push journaling (found %q)", version)
	}
	return nil
}

func pendingRefName(repoID int64, ref string) string {
	key := sha256.Sum256([]byte(fmt.Sprintf("%d\x00%s", repoID, ref)))
	return hex.EncodeToString(key[:]) + pendingRefSuffix
}

// RecordRefTransaction runs in Git's bare repository directory. The prepared
// callback still holds Git's ref locks and may reject a write to the journal.
func RecordRefTransaction(dir, phase, receiveID string, repoID int64, pusher string, input io.Reader) error {
	if !filepath.IsAbs(dir) || repoID <= 0 {
		return errors.New("invalid ref transaction destination")
	}
	if phase != "prepared" && phase != "committed" && phase != "aborted" {
		return errors.New("invalid ref transaction phase")
	}
	repoPath, err := os.Getwd()
	if err != nil {
		return err
	}
	scanner := bufio.NewScanner(input)
	staged := false
	for scanner.Scan() {
		before, rest, ok := strings.Cut(scanner.Text(), " ")
		after, ref, hasRef := strings.Cut(rest, " ")
		if !ok || !hasRef {
			return errors.New("invalid ref transaction input from Git")
		}
		if before == after || !strings.HasPrefix(ref, "refs/") || strings.HasPrefix(ref, journalRefPrefix) ||
			strings.HasPrefix(before, "ref:") || strings.HasPrefix(after, "ref:") {
			continue
		}
		if !validObjectID(before) || !validObjectID(after) || plumbing.ReferenceName(ref).Validate() != nil {
			return errors.New("invalid reference in transaction from Git")
		}
		update := RefUpdate{Name: ref, Before: before, After: after}
		err := withPendingRef(dir, pendingRefName(repoID, ref), true, func(path string, previous *pendingRef) error {
			if phase != "prepared" && (previous == nil || previous.ReceiveID != receiveID || previous.Updates[0] != update) {
				return nil
			}
			current, err := readGitRef(repoPath, ref)
			if err != nil {
				return err
			}
			if previous != nil {
				if previous.Updates[0].After == current {
					if err := readyPendingRef(dir, path, previous); err != nil {
						return err
					}
				} else if phase == "aborted" || (phase == "prepared" && previous.ReceiveID != receiveID) {
					if err := os.Remove(path); err != nil {
						return err
					}
				} else {
					// Packed-ref deletion can invoke the hook again in the same receive-pack.
					return nil
				}
			}
			if phase != "prepared" || receiveID == "" || current == update.After {
				return nil
			}
			record := pendingRef{ReceivedPush: newReceivedPush(repoID, pusher, []RefUpdate{update}), ReceiveID: receiveID}
			f, err := writeJournalFile(dir, filepath.Base(path), record)
			if err != nil {
				return err
			}
			staged = true
			return f.Close()
		})
		if err != nil {
			return err
		}
	}
	if err := scanner.Err(); err != nil || !staged {
		return err
	}
	folder, err := os.Open(dir)
	if err != nil {
		return err
	}
	defer folder.Close()
	return folder.Sync()
}

// The worker can confirm a committed value without holding a Git ref lock. A
// later writer must reconcile that value under the same journal lock before
// replacing it, so a quick follow-up push cannot hide the earlier commit.
func reconcilePendingRef(ctx context.Context, dir, name string, locateRepo func(context.Context, int64) (string, error)) error {
	var snapshot *pendingRef
	err := withPendingRef(dir, name, false, func(_ string, pending *pendingRef) error {
		snapshot = pending
		return nil
	})
	if err != nil || snapshot == nil {
		return err
	}
	if snapshot.requiresRust() {
		return nil
	}
	// Resolve the repository by ID in case its name or owner changed. Keep the
	// database lookup outside the file lock so it cannot block a native push.
	repoPath, err := locateRepo(ctx, snapshot.RepoID)
	if err != nil {
		return err
	}
	return withPendingRef(dir, name, false, func(path string, pending *pendingRef) error {
		if pending == nil || pending.ID != snapshot.ID {
			return nil
		}
		if repoPath == "" {
			return os.Remove(path)
		}
		update := pending.Updates[0]
		current, err := readGitRef(repoPath, update.Name)
		if err != nil && !errors.Is(err, ErrNotFound) {
			return err
		}
		if err == nil && current == update.After {
			return readyPendingRef(dir, path, pending)
		}
		if time.Since(pending.At) > unconfirmedPushTTL {
			return os.Remove(path)
		}
		return nil
	})
}

func readyPendingRef(dir, path string, record *pendingRef) error {
	if err := os.Rename(path, filepath.Join(dir, record.ID+".json")); err != nil {
		return err
	}
	folder, err := os.Open(dir)
	if err != nil {
		return err
	}
	defer folder.Close()
	return folder.Sync()
}

func withPendingRef(dir, name string, wait bool, work func(path string, pending *pendingRef) error) error {
	if len(name) != sha256.Size*2+len(pendingRefSuffix) || !strings.HasSuffix(name, pendingRefSuffix) {
		return errors.New("invalid ref journal filename")
	}
	if _, err := hex.DecodeString(strings.TrimSuffix(name, pendingRefSuffix)); err != nil {
		return err
	}
	// Keep a bounded set of stable lock inodes across hook processes and workers.
	lock, err := os.OpenFile(filepath.Join(dir, ".ref-lock-"+name[:2]), os.O_CREATE|os.O_RDWR|unix.O_NOFOLLOW, 0o600)
	if err != nil {
		return err
	}
	defer lock.Close()
	mode := unix.LOCK_EX
	if !wait {
		mode |= unix.LOCK_NB
	}
	if err := unix.Flock(int(lock.Fd()), mode); err != nil {
		if !wait && errors.Is(err, unix.EWOULDBLOCK) {
			return nil
		}
		return err
	}
	path := filepath.Join(dir, name)
	f, err := os.OpenFile(path, os.O_RDONLY|unix.O_NOFOLLOW, 0)
	if errors.Is(err, os.ErrNotExist) {
		return work(path, nil)
	}
	if err != nil {
		return err
	}
	defer f.Close()
	var record pendingRef
	if err := json.NewDecoder(f).Decode(&record); err != nil {
		return err
	}
	if record.ID == "" || !filepath.IsLocal(record.ID) || filepath.Base(record.ID) != record.ID || record.RepoID <= 0 ||
		len(record.Updates) != 1 || name != pendingRefName(record.RepoID, record.Updates[0].Name) {
		return errors.New("invalid pending ref journal record")
	}
	return work(path, &record)
}
