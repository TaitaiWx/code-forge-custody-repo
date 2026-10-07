package main

import (
	"archive/tar"
	"compress/gzip"
	"errors"
	"flag"
	"fmt"
	"io"
	"log/slog"
	"net/url"
	"os"
	"os/exec"
	"path/filepath"
	"strings"

	"github.com/fengwenxuan/forged/internal/backup"
	"github.com/fengwenxuan/forged/internal/config"
)

const backupUsage = `usage: forged backup [--data-dir=DIR] [--encrypt] [--passphrase-file=FILE] [--pg-dump] <out.tar.gz>

Snapshots the data dir (SQLite db, repos, release assets, registry blobs,
SSH host key, internal token) into a tar.gz. The internal token is what CI
secrets are keyed off, so restore onto a machine with the SAME archive.

  --data-dir         data dir to snapshot (default $FORGED_DATA_DIR or .)
  --encrypt          encrypt the archive (AES-256-GCM, Argon2id key) with
                     $FORGED_BACKUP_PASSPHRASE or --passphrase-file; ".enc"
                     is appended to the output name if missing
  --passphrase-file  read the passphrase from FILE (first line) instead of
                     $FORGED_BACKUP_PASSPHRASE
  --pg-dump          Postgres mode only: also run ` + "`pg_dump --format=custom`" + `
                     (must be on PATH) against $FORGED_DATABASE_URL, writing
                     <out>.pgdump next to the archive

Postgres mode (FORGED_DB_DRIVER=postgres): the database is NOT in the data
dir, so the archive only holds repos/assets/keys. Back the database up with
pg_dump (or pass --pg-dump) and restore it with pg_restore.
`

const restoreUsage = `usage: forged restore [--data-dir=DIR] [--force] [--passphrase-file=FILE] <in.tar.gz|in.tar.gz.enc>

Extracts an archive produced by ` + "`forged backup`" + ` (or the scheduled/admin
backups under <data-dir>/backups) into the data dir. Refuses a non-empty data
dir unless --force. Encrypted archives (.tar.gz.enc, detected by header) are
decrypted with $FORGED_BACKUP_PASSPHRASE or --passphrase-file.

Postgres mode: restore the database separately with pg_restore.
`

// parseInterspersed parses flags that may appear before or after positional
// arguments (`forged restore in.tar.gz --force` and `forged restore --force
// in.tar.gz` both work). Returns the positional arguments.
func parseInterspersed(fs *flag.FlagSet, args []string) ([]string, error) {
	var pos []string
	for {
		if err := fs.Parse(args); err != nil {
			return nil, err
		}
		if fs.NArg() == 0 {
			return pos, nil
		}
		pos = append(pos, fs.Arg(0))
		args = fs.Args()[1:]
	}
}

// loadPassphrase returns the passphrase from --passphrase-file if given,
// else from the config ($FORGED_BACKUP_PASSPHRASE).
func loadPassphrase(cfg *config.Config, file string) (string, error) {
	if file == "" {
		return cfg.BackupPassphrase, nil
	}
	b, err := os.ReadFile(file)
	if err != nil {
		return "", fmt.Errorf("read passphrase file: %w", err)
	}
	p, _, _ := strings.Cut(string(b), "\n")
	p = strings.TrimRight(p, "\r")
	if p == "" {
		return "", fmt.Errorf("passphrase file %s is empty", file)
	}
	return p, nil
}

// Backup writes a tar.gz of the entire data dir (db + repos + assets + host key + token).
// The output is portable across machines as long as the receiving forged uses the SAME internal token
// (otherwise CI secrets won't decrypt — they're keyed off the token).
func runBackup(args []string) error {
	fs := flag.NewFlagSet("backup", flag.ContinueOnError)
	dataDir := fs.String("data-dir", "", "data directory (default $FORGED_DATA_DIR or .)")
	encrypt := fs.Bool("encrypt", false, "encrypt with $FORGED_BACKUP_PASSPHRASE / --passphrase-file")
	passFile := fs.String("passphrase-file", "", "file holding the encryption passphrase")
	pgDump := fs.Bool("pg-dump", false, "Postgres mode: also run pg_dump to <out>.pgdump")
	fs.Usage = func() { fmt.Fprint(fs.Output(), backupUsage) }
	pos, err := parseInterspersed(fs, args)
	if err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return nil
		}
		return err
	}
	if len(pos) != 1 {
		return errors.New(strings.TrimSpace(backupUsage))
	}
	outPath := pos[0]

	cfg := config.FromEnv()
	if dd := resolveDataDir(*dataDir); dd != "" {
		cfg.DataDir = dd
	}
	if st, err := os.Stat(cfg.DataDir); err != nil || !st.IsDir() {
		return fmt.Errorf("data dir %q does not exist (use --data-dir or FORGED_DATA_DIR)", cfg.DataDir)
	}

	var pass string
	if *encrypt {
		if pass, err = loadPassphrase(cfg, *passFile); err != nil {
			return err
		}
		if pass == "" {
			return errors.New("--encrypt needs a passphrase: set FORGED_BACKUP_PASSPHRASE or pass --passphrase-file")
		}
	}

	if cfg.UsesPostgres() {
		if *pgDump {
			if err := runPGDump(cfg, outPath+".pgdump"); err != nil {
				return err
			}
		} else {
			fmt.Fprintln(os.Stderr, "WARNING: FORGED_DB_DRIVER=postgres — the database is NOT included in this archive.\n"+
				"         Back it up with: pg_dump --format=custom --file=forged.pgdump \"$FORGED_DATABASE_URL\"\n"+
				"         (or re-run with --pg-dump). Restore it with pg_restore.")
		}
	} else if *pgDump {
		return errors.New("--pg-dump only applies when FORGED_DB_DRIVER=postgres (SQLite forged.db is already in the archive)")
	}

	if pass == "" {
		if err := backupTo(cfg, outPath); err != nil {
			return err
		}
		slog.Info("backup complete", "data_dir", cfg.DataDir, "out", outPath)
		return nil
	}
	encPath := outPath
	if !strings.HasSuffix(encPath, backup.EncSuffix) {
		encPath += backup.EncSuffix
	}
	plain := encPath + ".plain.tmp"
	if err := backupTo(cfg, plain, encPath); err != nil {
		_ = os.Remove(plain)
		return err
	}
	if err := backup.EncryptFile(plain, encPath, pass); err != nil {
		_ = os.Remove(plain)
		return err
	}
	slog.Info("backup complete", "data_dir", cfg.DataDir, "out", encPath, "encrypted", true)
	return nil
}

// runPGDump dumps the Postgres database to dst with pg_dump's custom format.
func runPGDump(cfg *config.Config, dst string) error {
	bin, err := exec.LookPath("pg_dump")
	if err != nil {
		return errors.New("--pg-dump: pg_dump not found on PATH (install the postgresql-client package)")
	}
	dsn, err := cfg.DBDSN()
	if err != nil {
		return err
	}
	// Keep the password out of argv (visible in ps): hand it to pg_dump via
	// PGPASSWORD and pass the URL without it.
	dsn, password, err := splitPGPassword(dsn)
	if err != nil {
		return err
	}
	cmd := exec.Command(bin, "--format=custom", "--no-owner", "--file="+dst, dsn)
	cmd.Env = os.Environ()
	if password != "" {
		cmd.Env = append(cmd.Env, "PGPASSWORD="+password)
	}
	cmd.Stdout = os.Stderr
	cmd.Stderr = os.Stderr
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("pg_dump failed: %w", err)
	}
	slog.Info("pg_dump complete", "out", dst)
	return nil
}

// splitPGPassword strips the password from a postgres:// URL and returns it
// separately so it can be passed through the environment.
func splitPGPassword(dsn string) (string, string, error) {
	u, err := url.Parse(dsn)
	if err != nil {
		return "", "", fmt.Errorf("parse database url: %w", err)
	}
	if u.User == nil {
		return dsn, "", nil
	}
	password, ok := u.User.Password()
	if !ok {
		return dsn, "", nil
	}
	u.User = url.User(u.User.Username())
	return u.String(), password, nil
}

// backupTo writes a tar.gz of cfg.DataDir to outPath. The backups dir (the
// scheduler's own archives) is skipped, as is any path in skip (e.g. the
// final encrypted output when outPath is a temp file inside the data dir).
func backupTo(cfg *config.Config, outPath string, skip ...string) error {
	out, err := os.Create(outPath)
	if err != nil {
		return err
	}
	defer out.Close()
	gw := gzip.NewWriter(out)
	tw := tar.NewWriter(gw)

	abs, err := filepath.Abs(cfg.DataDir)
	if err != nil {
		return err
	}
	skipAbs := map[string]bool{}
	for _, p := range append([]string{outPath}, skip...) {
		if a, err := filepath.Abs(p); err == nil {
			skipAbs[a] = true
		}
	}
	backupsAbs, _ := filepath.Abs(cfg.BackupsDir())
	walkErr := filepath.Walk(abs, func(path string, info os.FileInfo, err error) error {
		if err != nil {
			return err
		}
		// Skip the output file if it happens to be inside the data dir.
		if skipAbs[path] {
			return nil
		}
		if path == backupsAbs && info.IsDir() {
			return filepath.SkipDir
		}
		// Skip CI cache (transient) and the cron's scheduled-runs sqlite locks.
		rel, _ := filepath.Rel(abs, path)
		if rel == "." {
			return nil
		}
		if strings.HasPrefix(rel, "ci-cache/") || strings.HasPrefix(rel, "artifacts/p") {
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
		if !info.Mode().IsRegular() {
			return nil
		}
		f, err := os.Open(path)
		if err != nil {
			return err
		}
		_, err = io.Copy(tw, f)
		f.Close()
		return err
	})
	if walkErr != nil {
		return walkErr
	}
	if err := tw.Close(); err != nil {
		return err
	}
	if err := gw.Close(); err != nil {
		return err
	}
	return out.Close()
}

// Restore extracts a tar.gz (optionally encrypted) produced by `forged backup`
// into the configured data dir. Refuses to overwrite a non-empty data dir unless --force.
func runRestore(args []string) error {
	fs := flag.NewFlagSet("restore", flag.ContinueOnError)
	dataDir := fs.String("data-dir", "", "data directory (default $FORGED_DATA_DIR or .)")
	force := fs.Bool("force", false, "overwrite a non-empty data dir")
	fs.BoolVar(force, "f", false, "shorthand for --force")
	passFile := fs.String("passphrase-file", "", "file holding the decryption passphrase")
	fs.Usage = func() { fmt.Fprint(fs.Output(), restoreUsage) }
	pos, err := parseInterspersed(fs, args)
	if err != nil {
		if errors.Is(err, flag.ErrHelp) {
			return nil
		}
		return err
	}
	if len(pos) != 1 {
		return errors.New(strings.TrimSpace(restoreUsage))
	}
	inPath := pos[0]

	cfg := config.FromEnv()
	if dd := resolveDataDir(*dataDir); dd != "" {
		cfg.DataDir = dd
	}
	pass, err := loadPassphrase(cfg, *passFile)
	if err != nil {
		return err
	}
	dir := cfg.DataDir
	if !*force {
		entries, _ := os.ReadDir(dir)
		non := 0
		for _, e := range entries {
			if !strings.HasPrefix(e.Name(), ".") {
				non++
			}
		}
		if non > 0 {
			return fmt.Errorf("data dir %q is not empty; pass --force to overwrite", dir)
		}
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	if err := restoreFrom(inPath, dir, pass); err != nil {
		return err
	}
	slog.Info("restore complete", "data_dir", dir)
	if cfg.UsesPostgres() {
		fmt.Fprintln(os.Stderr, "NOTE: FORGED_DB_DRIVER=postgres — restore the database separately:\n"+
			"      pg_restore --clean --if-exists --no-owner -d \"$FORGED_DATABASE_URL\" forged.pgdump")
	}
	return nil
}

// restoreFrom extracts the archive at inPath into dir. Encrypted archives
// (forged header, normally .tar.gz.enc) are decrypted on the fly with pass.
func restoreFrom(inPath, dir, pass string) error {
	in, _, err := backup.OpenArchive(inPath, pass)
	if err != nil {
		return err
	}
	defer in.Close()
	gr, err := gzip.NewReader(in)
	if err != nil {
		return fmt.Errorf("%s: not a gzip archive: %w", inPath, err)
	}
	defer gr.Close()
	tr := tar.NewReader(gr)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			return nil
		}
		if err != nil {
			return err
		}
		// Reject path traversal.
		if strings.Contains(hdr.Name, "..") {
			continue
		}
		dst := filepath.Join(dir, hdr.Name)
		switch hdr.Typeflag {
		case tar.TypeDir:
			if err := os.MkdirAll(dst, os.FileMode(hdr.Mode)|0o700); err != nil {
				return err
			}
		case tar.TypeReg:
			if err := os.MkdirAll(filepath.Dir(dst), 0o755); err != nil {
				return err
			}
			f, err := os.OpenFile(dst, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, os.FileMode(hdr.Mode))
			if err != nil {
				return err
			}
			if _, err := io.Copy(f, tr); err != nil {
				f.Close()
				return err
			}
			if err := f.Close(); err != nil {
				return err
			}
		}
	}
}
