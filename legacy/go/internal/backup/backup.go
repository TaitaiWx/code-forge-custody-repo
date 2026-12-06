// Package backup writes / verifies / prunes data-dir snapshots.
//
// A backup is a single .tar.gz file under <dataDir>/backups/, named
// forged-YYYYMMDD-HHMMSS.tar.gz (or .tar.gz.enc when FORGED_BACKUP_PASSPHRASE
// is set — see encrypt.go), containing the entire data dir except the
// backups dir itself (no recursive snapshots).
package backup

import (
	"archive/tar"
	"compress/gzip"
	"context"
	"errors"
	"io"
	"log/slog"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"golang.org/x/sys/unix"

	"github.com/fengwenxuan/forged/internal/metrics"
)

const NamePrefix = "forged-"
const NameSuffix = ".tar.gz"

// EncSuffix is appended to NameSuffix for passphrase-encrypted archives.
const EncSuffix = ".enc"

const (
	backupLockName     = ".forged-backups.lock"
	snapshotWorkPrefix = ".forged-snapshot-work-"
)

// ErrBackupInProgress means another backup producer owns the destination.
var ErrBackupInProgress = errors.New("a backup is already running in this directory")

// isArchiveName reports whether name is a plain or encrypted backup archive.
func isArchiveName(name string) bool {
	return strings.HasPrefix(name, NamePrefix) &&
		(strings.HasSuffix(name, NameSuffix) || strings.HasSuffix(name, NameSuffix+EncSuffix))
}

// File describes a single backup archive on disk.
type File struct {
	Name      string    `json:"name"`
	Bytes     int64     `json:"bytes"`
	Entries   int       `json:"entries"`
	CreatedAt time.Time `json:"created_at"`
	Encrypted bool      `json:"encrypted"`
	Healthy   bool      `json:"healthy"`
	Error     string    `json:"error,omitempty"`
}

// CreateEncrypted is the encryption-aware variant. If `passphrase` is non-empty
// the resulting tarball is wrapped in AES-GCM-via-Argon2id (see encrypt.go)
// and named .tar.gz.enc instead of .tar.gz. Use DecryptFile to round-trip.
func CreateEncrypted(ctx context.Context, dataDir, backupsDir, passphrase string) (string, error) {
	return Snapshotter{DataDir: dataDir, BackupsDir: backupsDir, Passphrase: passphrase}.Create(ctx)
}

// Create snapshots `dataDir` into a new tarball under `backupsDir`.
// Returns the absolute path of the created file.
func Create(ctx context.Context, dataDir, backupsDir string) (string, error) {
	return CreateEncrypted(ctx, dataDir, backupsDir, "")
}

func (s Snapshotter) Create(ctx context.Context) (string, error) {
	lock, err := lockBackupsDir(s.BackupsDir)
	if err != nil {
		return "", err
	}
	defer lock.Close()
	if err := clearAbandonedWork(s.BackupsDir); err != nil {
		return "", err
	}
	return s.createLocked(ctx)
}

func (s Snapshotter) createLocked(ctx context.Context) (string, error) {
	if err := ctx.Err(); err != nil {
		return "", err
	}
	work, err := os.MkdirTemp(s.BackupsDir, snapshotWorkPrefix)
	if err != nil {
		return "", err
	}
	defer os.RemoveAll(work)
	name := NamePrefix + time.Now().UTC().Format("20060102-150405.000000000") + NameSuffix
	if s.Passphrase != "" {
		name += EncSuffix
	}
	out := filepath.Join(s.BackupsDir, name)

	database, cleanup, err := s.prepareDatabase(ctx, work)
	if err != nil {
		return "", err
	}
	defer cleanup()

	tmp, err := os.OpenFile(filepath.Join(work, "archive"), os.O_CREATE|os.O_EXCL|os.O_WRONLY, 0o600)
	if err != nil {
		return "", err
	}
	defer tmp.Close()
	write := func(dst io.Writer) error { return s.writeTarGzip(ctx, dst, database) }
	if s.Passphrase != "" {
		err = EncryptFromWriter(tmp, s.Passphrase, write)
	} else {
		err = write(tmp)
	}
	if err != nil {
		return "", err
	}
	if err := tmp.Sync(); err != nil {
		return "", err
	}
	if err := tmp.Close(); err != nil {
		return "", err
	}
	if err := ctx.Err(); err != nil {
		return "", err
	}
	if err := os.Rename(tmp.Name(), out); err != nil {
		return "", err
	}
	metrics.BackupSucceeded(time.Now())
	return out, nil
}

func lockBackupsDir(dir string) (*os.File, error) {
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return nil, err
	}
	lock, err := os.OpenFile(filepath.Join(dir, backupLockName), os.O_CREATE|os.O_RDWR, 0o600)
	if err != nil {
		return nil, err
	}
	if err := unix.Flock(int(lock.Fd()), unix.LOCK_EX|unix.LOCK_NB); err != nil {
		_ = lock.Close()
		if errors.Is(err, unix.EWOULDBLOCK) {
			return nil, ErrBackupInProgress
		}
		return nil, err
	}
	return lock, nil
}

// Only call while holding the destination lock. The same lock covers every
// producer that uses this workspace prefix, so a leftover workspace is stale.
func clearAbandonedWork(dir string) error {
	entries, err := os.ReadDir(dir)
	if err != nil {
		return err
	}
	for _, entry := range entries {
		if entry.IsDir() && strings.HasPrefix(entry.Name(), snapshotWorkPrefix) {
			if err := os.RemoveAll(filepath.Join(dir, entry.Name())); err != nil {
				return err
			}
		}
	}
	return nil
}

// WriteDataArchive archives files for the offline CLI. Callers can supply
// archive and dump output paths that must be skipped within the data directory.
func (s Snapshotter) WriteDataArchive(ctx context.Context, dst io.Writer, omit []string) error {
	return s.writeTarGzip(ctx, dst, nil, omit...)
}

func (s Snapshotter) writeTarGzip(ctx context.Context, dst io.Writer, database *snapshotFile, omit ...string) error {
	gw := gzip.NewWriter(dst)
	tw := tar.NewWriter(gw)
	tree, err := s.archiveTree(tw, omit)
	if err != nil {
		return err
	}
	if database != nil {
		if err := tw.WriteHeader(&tar.Header{Name: database.name, Mode: 0o600, Size: database.size, Typeflag: tar.TypeReg}); err != nil {
			return err
		}
		if _, err := io.Copy(tw, snapshotReader{ctx: ctx, source: database.reader}); err != nil {
			return err
		}
	}

	if err := tree.walk(ctx, tree.dataRoot, ""); err != nil {
		return err
	}
	if err := tw.Close(); err != nil {
		return err
	}
	return gw.Close()
}

// List returns all backups in `backupsDir`, newest first.
// Each entry's `Healthy` is set to false if the gzip header / tar parse fails;
// `Entries` is filled when verify=true (slower but checks integrity).
// Encrypted archives are listed but, without a passphrase, report
// Healthy=false on verify; use ListWithPassphrase to verify them.
func List(backupsDir string, verify bool) ([]File, error) {
	return ListWithPassphrase(backupsDir, verify, "")
}

// ListWithPassphrase is List with the passphrase used to decrypt
// .tar.gz.enc archives during verification.
func ListWithPassphrase(backupsDir string, verify bool, passphrase string) ([]File, error) {
	if backupsDir == "" {
		return nil, nil
	}
	entries, err := os.ReadDir(backupsDir)
	if err != nil {
		if os.IsNotExist(err) {
			return nil, nil
		}
		return nil, err
	}
	var out []File
	for _, e := range entries {
		if e.IsDir() || SafeName(e.Name()) != nil {
			continue
		}
		fi, err := e.Info()
		if err != nil || !fi.Mode().IsRegular() {
			continue
		}
		bf := File{
			Name:      e.Name(),
			Bytes:     fi.Size(),
			CreatedAt: fi.ModTime().UTC(),
			Encrypted: strings.HasSuffix(e.Name(), EncSuffix),
			Healthy:   true,
		}
		if verify {
			n, err := Verify(filepath.Join(backupsDir, e.Name()), passphrase)
			if err != nil {
				bf.Healthy = false
				bf.Error = err.Error()
			}
			bf.Entries = n
		}
		out = append(out, bf)
	}
	sort.Slice(out, func(i, j int) bool { return out[i].CreatedAt.After(out[j].CreatedAt) })
	return out, nil
}

// Prune removes the oldest backups so that at most `keep` remain.
// keep<=0 disables pruning. Returns the names of files removed.
func Prune(backupsDir string, keep int) ([]string, error) {
	if keep <= 0 {
		return nil, nil
	}
	files, err := List(backupsDir, false)
	if err != nil {
		return nil, err
	}
	if len(files) <= keep {
		return nil, nil
	}
	var removed []string
	for _, f := range files[keep:] {
		path := filepath.Join(backupsDir, f.Name)
		if err := os.Remove(path); err != nil {
			return removed, err
		}
		removed = append(removed, f.Name)
	}
	return removed, nil
}

// SafeName validates a backup filename to defend against path traversal.
func SafeName(name string) error {
	if !isArchiveName(name) {
		return errors.New("invalid backup name")
	}
	if strings.ContainsAny(name, "/\\") || strings.Contains(name, "..") {
		return errors.New("invalid backup name")
	}
	return nil
}

// Verify reads the whole archive (decrypting it first when encrypted) and
// returns the number of tar entries. Any gzip/tar/AEAD error means the
// archive cannot be restored.
func Verify(path, passphrase string) (int, error) {
	f, _, err := OpenArchive(path, passphrase)
	if err != nil {
		return 0, err
	}
	defer f.Close()
	n, _, err := verifyTar(f)
	return n, err
}

func verifyTar(src io.Reader) (entries int, postgres bool, err error) {
	gr, err := gzip.NewReader(src)
	if err != nil {
		return 0, false, err
	}
	defer gr.Close()
	tr := tar.NewReader(gr)
	for {
		hdr, err := tr.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return entries, postgres, err
		}
		entries++
		if IsPostgresDumpEntry(hdr.Name) {
			if postgres || hdr.Typeflag != tar.TypeReg {
				return entries, postgres, errors.New("invalid PostgreSQL backup entry")
			}
			if _, err := postgresDumpReader(tr); err != nil {
				return entries, postgres, err
			}
			postgres = true
		}
	}
	if _, err := io.Copy(io.Discard, gr); err != nil {
		return entries, postgres, err
	}
	_, err = io.Copy(io.Discard, src)
	return entries, postgres, err
}

// Scheduler runs a periodic backup loop in the background.
// intervalHours <= 0 disables. retain <= 0 keeps all snapshots.
type Scheduler struct {
	snapshot Snapshotter
	interval time.Duration
	retain   int
	cancel   context.CancelFunc
	done     chan struct{}
}

func NewScheduler(snapshot Snapshotter, intervalHours, retain int) *Scheduler {
	return &Scheduler{
		snapshot: snapshot,
		interval: time.Duration(intervalHours) * time.Hour,
		retain:   retain,
	}
}

func (s *Scheduler) Start(ctx context.Context) {
	if s.interval <= 0 {
		slog.Info("backup scheduler disabled (FORGED_BACKUP_SCHEDULE_HOURS=0)")
		return
	}
	ctx, s.cancel = context.WithCancel(ctx)
	s.done = make(chan struct{})
	go s.loop(ctx)
}

func (s *Scheduler) loop(ctx context.Context) {
	defer close(s.done)
	slog.Info("backup scheduler started", "interval", s.interval, "retain", s.retain)
	timer := time.NewTimer(0)
	defer timer.Stop()
	for {
		select {
		case <-ctx.Done():
			return
		case <-timer.C:
			wait, err := s.runOnce(ctx)
			if err != nil && ctx.Err() == nil {
				slog.Error("scheduled backup failed", "err", err)
			}
			timer.Reset(wait)
		}
	}
}

func (s *Scheduler) runOnce(ctx context.Context) (time.Duration, error) {
	dir := s.snapshot.BackupsDir
	retry := min(s.interval, 5*time.Minute)
	lock, err := lockBackupsDir(dir)
	if errors.Is(err, ErrBackupInProgress) {
		return min(s.interval, 2*time.Second), nil
	}
	if err != nil {
		return retry, err
	}
	defer lock.Close()
	if err := clearAbandonedWork(dir); err != nil {
		return retry, err
	}
	files, err := List(dir, false)
	if err != nil {
		return retry, err
	}
	if len(files) > 0 {
		if wait := time.Until(files[0].CreatedAt.Add(s.interval)); wait > 0 {
			return min(wait, s.interval), nil
		}
	}
	path, err := s.snapshot.createLocked(ctx)
	if err != nil {
		return retry, err
	}
	slog.Info("scheduled backup created", "path", path, "encrypted", s.snapshot.Passphrase != "")
	if removed, err := Prune(dir, s.retain); err != nil {
		slog.Warn("backup prune", "err", err)
	} else if len(removed) > 0 {
		slog.Info("backup pruned", "removed", removed)
	}
	return s.interval, nil
}

func (s *Scheduler) Stop() {
	if s.cancel != nil {
		s.cancel()
		<-s.done
	}
}
