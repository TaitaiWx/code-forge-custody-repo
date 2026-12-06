package git

import (
	"bufio"
	"context"
	"crypto/rand"
	"encoding/hex"
	"encoding/json"
	"errors"
	"fmt"
	"io"
	"log/slog"
	"os"
	"path/filepath"
	"strings"
	"time"

	"golang.org/x/sys/unix"
)

const pendingPushPrefix = ".pending-"
const unconfirmedPushTTL = 24 * time.Hour

type RefUpdate struct {
	Name       string
	Before     string
	After      string
	VerifyRef  string `json:",omitempty"`
	VerifySHA  string `json:",omitempty"`
	UpdateHead bool   `json:"-"`
	fork       *verifiedBranch
}

type ReceivedPush struct {
	ID       string
	RepoID   int64
	Pusher   string
	At       time.Time
	Updates  []RefUpdate
	Prepared bool           `json:",omitempty"`
	Merge    *RecordedMerge `json:",omitempty"`
	// Repository initialization has Rust-specific default branch recovery.
	Initialization *json.RawMessage `json:",omitempty"`
}

func (event ReceivedPush) requiresRust() bool {
	if event.Initialization != nil {
		return true
	}
	for _, update := range event.Updates {
		if len(update.After) == 64 {
			return true
		}
	}
	return false
}

type RecordedMerge struct {
	PRID       int64
	Auto       bool
	QueueEntry int64 `json:",omitempty"`
	Payload    json.RawMessage
}

type PushJournal struct {
	dir        string
	executable string
}

func NewPushJournal(reposRoot, executable string) (*PushJournal, error) {
	dir, err := filepath.Abs(filepath.Join(reposRoot, ".forged-push-outbox"))
	if err != nil {
		return nil, err
	}
	if err := os.MkdirAll(dir, 0o700); err != nil {
		return nil, err
	}
	return &PushJournal{dir: dir, executable: executable}, nil
}

// CheckWritable probes the journal volume used by Git, which can be mounted
// separately from Forge's data directory.
func (j *PushJournal) CheckWritable() error {
	f, err := os.CreateTemp(j.dir, pendingPushPrefix+"probe-*")
	if err != nil {
		return err
	}
	return errors.Join(f.Close(), os.Remove(f.Name()))
}

// ReceiveEnvironment is supplied by Forge to Git, never by a remote client.
func (j *PushJournal) ReceiveEnvironment() []string {
	if j == nil {
		return nil
	}
	return append(j.hookEnvironment(), "FORGED_PUSH_RECEIVE_ID="+rand.Text())
}

func (j *PushJournal) hookEnvironment() []string {
	return []string{"FORGED_REF_JOURNAL=" + j.dir, "FORGED_REF_EXECUTABLE=" + j.executable}
}

// RecordReceivedPush supports in-flight pushes from an older Forge instance
// that still uses the post-receive hook during an upgrade.
func RecordReceivedPush(dir string, repoID int64, pusher string, input io.Reader) error {
	if !filepath.IsAbs(dir) || repoID <= 0 {
		return errors.New("invalid push journal destination")
	}
	var updates []RefUpdate
	scanner := bufio.NewScanner(input)
	for scanner.Scan() {
		old, rest, ok := strings.Cut(scanner.Text(), " ")
		newSHA, ref, hasRef := strings.Cut(rest, " ")
		if !ok || !hasRef || !validObjectID(old) || !validObjectID(newSHA) || !strings.HasPrefix(ref, "refs/") {
			return errors.New("invalid ref update from Git")
		}
		if old != newSHA {
			updates = append(updates, RefUpdate{Name: ref, Before: old, After: newSHA})
		}
	}
	if err := scanner.Err(); err != nil || len(updates) == 0 {
		return err
	}
	event := newReceivedPush(repoID, pusher, updates)
	f, err := writePushRecord(dir, event, ".json")
	if err != nil {
		return err
	}
	return f.Close()
}

func newReceivedPush(repoID int64, pusher string, updates []RefUpdate) ReceivedPush {
	at := time.Now().UTC()
	id := at.Format("20060102T150405.000000000Z") + "-" + rand.Text()
	return ReceivedPush{ID: id, RepoID: repoID, Pusher: pusher, At: at, Updates: updates}
}

func writePushRecord(dir string, event ReceivedPush, suffix string) (*os.File, error) {
	return writeJournalFile(dir, event.ID+suffix, event)
}

func writeJournalFile(dir, name string, record any) (*os.File, error) {
	f, err := os.CreateTemp(dir, pendingPushPrefix+"*")
	if err != nil {
		return nil, err
	}
	defer os.Remove(f.Name())
	if err := unix.Flock(int(f.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		_ = f.Close()
		return nil, err
	}
	if err := json.NewEncoder(f).Encode(record); err != nil {
		_ = f.Close()
		return nil, err
	}
	if err := f.Sync(); err != nil {
		_ = f.Close()
		return nil, err
	}
	if err := os.Rename(f.Name(), filepath.Join(dir, name)); err != nil {
		_ = f.Close()
		return nil, err
	}
	return f, nil
}

func validObjectID(value string) bool {
	if len(value) != 40 && len(value) != 64 {
		return false
	}
	_, err := hex.DecodeString(value)
	return err == nil
}

// Drain claims ready files through the shared volume, retaining them until all
// required effects are committed. Each replica can process different pushes.
func (j *PushJournal) Drain(ctx context.Context, dispatch func(context.Context, ReceivedPush) error, locateRepo func(context.Context, int64) (string, error)) error {
	entries, err := os.ReadDir(j.dir)
	if err != nil {
		return err
	}
	var firstFailure error
	for _, entry := range entries {
		if err := ctx.Err(); err != nil {
			return err
		}
		name := entry.Name()
		if !entry.Type().IsRegular() {
			continue
		}
		var err error
		switch {
		case strings.HasSuffix(name, pendingRefSuffix) && locateRepo != nil:
			err = reconcilePendingRef(ctx, j.dir, name, locateRepo)
		case strings.HasSuffix(name, ".json"), strings.HasSuffix(name, ".ref"), strings.HasPrefix(name, pendingPushPrefix):
			err = j.consume(ctx, name, dispatch)
		}
		if err != nil && firstFailure == nil {
			firstFailure = fmt.Errorf("push %s: %w", name, err)
		}
	}
	return firstFailure
}

func (j *PushJournal) consume(ctx context.Context, name string, dispatch func(context.Context, ReceivedPush) error) error {
	path := filepath.Join(j.dir, name)
	f, err := os.OpenFile(path, os.O_RDWR|unix.O_NOFOLLOW, 0)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	defer f.Close()
	if err := unix.Flock(int(f.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		if errors.Is(err, unix.EWOULDBLOCK) {
			return nil
		}
		return err
	}
	info, err := os.Lstat(path)
	if errors.Is(err, os.ErrNotExist) {
		return nil
	}
	if err != nil {
		return err
	}
	if strings.HasPrefix(name, pendingPushPrefix) {
		if time.Since(info.ModTime()) > unconfirmedPushTTL {
			return os.Remove(path)
		}
		return nil
	}
	var event ReceivedPush
	if err := json.NewDecoder(f).Decode(&event); err != nil {
		return err
	}
	suffix := ".json"
	if event.Prepared {
		suffix = ".ref"
	}
	if event.ID+suffix != name || event.RepoID <= 0 {
		return errors.New("invalid push journal record")
	}
	if event.requiresRust() {
		return nil
	}
	if err := dispatch(ctx, event); errors.Is(err, ErrRefNotPublished) {
		if time.Since(info.ModTime()) > unconfirmedPushTTL {
			return os.Remove(path)
		}
		return nil
	} else if err != nil {
		return err
	}
	return os.Remove(path)
}

func (j *PushJournal) Run(ctx context.Context, dispatch func(context.Context, ReceivedPush) error, locateRepo func(context.Context, int64) (string, error)) {
	for {
		pass, cancel := context.WithTimeout(ctx, 20*time.Second)
		err := j.Drain(pass, dispatch, locateRepo)
		cancel()
		wait := time.Second
		if err != nil && ctx.Err() == nil {
			slog.Warn("git push journal", "err", err)
			wait = 3 * time.Second
		}
		select {
		case <-ctx.Done():
			return
		case <-time.After(wait):
		}
	}
}
