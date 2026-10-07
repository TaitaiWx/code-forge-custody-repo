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
	"fmt"
	"io"
	"log/slog"
	"os"
	"path/filepath"
	"sort"
	"strings"
	"time"

	"github.com/fengwenxuan/forged/internal/metrics"
)

const NamePrefix = "forged-"
const NameSuffix = ".tar.gz"

// EncSuffix is appended to NameSuffix for passphrase-encrypted archives.
const EncSuffix = ".enc"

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
	plain, err := Create(ctx, dataDir, backupsDir)
	if err != nil {
		return "", err
	}
	if passphrase == "" {
		metrics.BackupSucceeded(time.Now())
		return plain, nil
	}
	enc := plain + EncSuffix
	if err := EncryptFile(plain, enc, passphrase); err != nil {
		_ = os.Remove(plain)
		return "", err
	}
	metrics.BackupSucceeded(time.Now())
	return enc, nil
}

// Create snapshots `dataDir` into a new tarball under `backupsDir`.
// Returns the absolute path of the created file.
func Create(ctx context.Context, dataDir, backupsDir string) (string, error) {
	if err := os.MkdirAll(backupsDir, 0o755); err != nil {
		return "", err
	}
	name := fmt.Sprintf("%s%s%s", NamePrefix, time.Now().UTC().Format("20060102-150405"), NameSuffix)
	out := filepath.Join(backupsDir, name)

	tmp, err := os.Create(out + ".tmp")
	if err != nil {
		return "", err
	}
	cleanup := true
	defer func() {
		if cleanup {
			_ = tmp.Close()
			_ = os.Remove(out + ".tmp")
		}
	}()

	gw := gzip.NewWriter(tmp)
	tw := tar.NewWriter(gw)

	rootAbs, err := filepath.Abs(dataDir)
	if err != nil {
		return "", err
	}
	backupsAbs, _ := filepath.Abs(backupsDir)

	walkErr := filepath.Walk(rootAbs, func(path string, info os.FileInfo, err error) error {
		if err != nil {
			return nil
		}
		if backupsAbs != "" && (path == backupsAbs || strings.HasPrefix(path, backupsAbs+string(filepath.Separator))) {
			return nil
		}
		select {
		case <-ctx.Done():
			return ctx.Err()
		default:
		}
		rel, err := filepath.Rel(rootAbs, path)
		if err != nil {
			return err
		}
		if rel == "." {
			return nil
		}
		hdr, err := tar.FileInfoHeader(info, "")
		if err != nil {
			return err
		}
		hdr.Name = rel
		if err := tw.WriteHeader(hdr); err != nil {
			return err
		}
		if info.Mode().IsRegular() {
			f, err := os.Open(path)
			if err != nil {
				return err
			}
			_, copyErr := io.Copy(tw, f)
			f.Close()
			if copyErr != nil {
				return copyErr
			}
		}
		return nil
	})
	if walkErr != nil {
		return "", walkErr
	}
	if err := tw.Close(); err != nil {
		return "", err
	}
	if err := gw.Close(); err != nil {
		return "", err
	}
	if err := tmp.Close(); err != nil {
		return "", err
	}
	if err := os.Rename(out+".tmp", out); err != nil {
		return "", err
	}
	cleanup = false
	return out, nil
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
		if e.IsDir() || !isArchiveName(e.Name()) {
			continue
		}
		fi, err := e.Info()
		if err != nil {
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
	gr, err := gzip.NewReader(f)
	if err != nil {
		return 0, err
	}
	defer gr.Close()
	tr := tar.NewReader(gr)
	n := 0
	for {
		_, err := tr.Next()
		if errors.Is(err, io.EOF) {
			break
		}
		if err != nil {
			return n, err
		}
		n++
	}
	return n, nil
}

// Scheduler runs a periodic backup loop in the background.
// intervalHours <= 0 disables. retain <= 0 keeps all snapshots.
type Scheduler struct {
	dataDir       string
	backupsDir    string
	intervalHours int
	retain        int
	passphrase    string // empty = unencrypted
	stop          chan struct{}
}

func NewScheduler(dataDir, backupsDir string, intervalHours, retain int) *Scheduler {
	return &Scheduler{
		dataDir:       dataDir,
		backupsDir:    backupsDir,
		intervalHours: intervalHours,
		retain:        retain,
		stop:          make(chan struct{}),
	}
}

// SetPassphrase enables transparent AES-GCM encryption on every scheduled
// backup using the given Argon2id-derived key. Empty disables.
func (s *Scheduler) SetPassphrase(p string) { s.passphrase = p }

func (s *Scheduler) Start(ctx context.Context) {
	if s.intervalHours <= 0 {
		slog.Info("backup scheduler disabled (FORGED_BACKUP_SCHEDULE_HOURS=0)")
		return
	}
	go s.loop(ctx)
}

func (s *Scheduler) loop(ctx context.Context) {
	tick := time.NewTicker(time.Duration(s.intervalHours) * time.Hour)
	defer tick.Stop()
	slog.Info("backup scheduler started", "interval_hours", s.intervalHours, "retain", s.retain)
	for {
		select {
		case <-ctx.Done():
			return
		case <-s.stop:
			return
		case <-tick.C:
			path, err := CreateEncrypted(ctx, s.dataDir, s.backupsDir, s.passphrase)
			if err != nil {
				slog.Error("scheduled backup failed", "err", err)
				continue
			}
			slog.Info("scheduled backup created", "path", path, "encrypted", s.passphrase != "")
			if removed, err := Prune(s.backupsDir, s.retain); err != nil {
				slog.Warn("backup prune", "err", err)
			} else if len(removed) > 0 {
				slog.Info("backup pruned", "removed", removed)
			}
		}
	}
}

func (s *Scheduler) Stop() {
	close(s.stop)
}
