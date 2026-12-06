package main

import (
	"archive/tar"
	"compress/gzip"
	"context"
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

	"github.com/jackc/pgx/v5"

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
                     <out>.pgdump (or <out>.pgdump.enc with --encrypt)

Postgres mode (FORGED_DB_DRIVER=postgres): the database is NOT in the data
dir, so the archive only holds repos/assets/keys. Pass --pg-dump for a paired
database dump. Stop writers before creating a paired backup.
`

const restoreUsage = `usage: forged restore [--data-dir=DIR] [--force] [--passphrase-file=FILE] <in.tar.gz|in.tar.gz.enc>
       forged restore --pg-dump [--passphrase-file=FILE] <snapshot archive or .pgdump[.enc]>

Extracts an archive produced by ` + "`forged backup`" + ` (or the scheduled/admin
backups under <data-dir>/backups) into the data dir. Refuses a non-empty data
dir unless --force. Encrypted archives (.tar.gz.enc, detected by header) are
decrypted with $FORGED_BACKUP_PASSPHRASE or --passphrase-file.

With --pg-dump, restore the database separately into a fresh, empty
PostgreSQL database at $FORGED_DATABASE_URL. The data directory is untouched.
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
	pgDump := fs.Bool("pg-dump", false, "Postgres mode: include a paired database dump")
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

	if *pgDump && !cfg.UsesPostgres() {
		return errors.New("--pg-dump only applies when FORGED_DB_DRIVER=postgres (SQLite forged.db is already in the archive)")
	}
	if cfg.UsesPostgres() && !*pgDump {
		fmt.Fprintln(os.Stderr, "WARNING: PostgreSQL is not included in the data archive. Use --pg-dump for a paired database backup.")
	}

	archivePath, dumpPath := outPath, outPath+".pgdump"
	if *encrypt {
		outBase := strings.TrimSuffix(outPath, backup.EncSuffix)
		archivePath, dumpPath = outBase+backup.EncSuffix, outBase+".pgdump"+backup.EncSuffix
	}
	archive, err := os.CreateTemp(filepath.Dir(archivePath), ".forged-backup-*")
	if err != nil {
		return err
	}
	defer os.Remove(archive.Name())
	defer archive.Close()
	// The two backup outputs may be inside the archived directory.
	skipped := []string{archive.Name(), archivePath, dumpPath}
	if err := writeDataArchive(cfg, archive, pass, skipped); err != nil {
		return err
	}
	if err := syncAndClose(archive); err != nil {
		return err
	}
	if *pgDump {
		dump, err := os.CreateTemp(filepath.Dir(dumpPath), ".forged-pgdump-*")
		if err != nil {
			return err
		}
		defer os.Remove(dump.Name())
		defer dump.Close()
		if err := runPGDump(context.Background(), cfg, dump, pass); err != nil {
			return err
		}
		if err := syncAndClose(dump); err != nil {
			return err
		}
		if err := os.Rename(dump.Name(), dumpPath); err != nil {
			return err
		}
		slog.Info("pg_dump complete", "out", dumpPath, "encrypted", *encrypt)
	}
	if err := os.Rename(archive.Name(), archivePath); err != nil {
		return err
	}
	slog.Info("backup complete", "data_dir", cfg.DataDir, "out", archivePath, "encrypted", *encrypt)
	return nil
}

func syncAndClose(out *os.File) error {
	if err := out.Sync(); err != nil {
		return err
	}
	return out.Close()
}

func postgresCommand(ctx context.Context, cfg *config.Config, name string, args ...string) (*exec.Cmd, error) {
	bin, err := exec.LookPath(name)
	if err != nil {
		return nil, fmt.Errorf("--pg-dump: %s not found on PATH (install the PostgreSQL client tools)", name)
	}
	if !cfg.UsesPostgres() {
		return nil, errors.New("--pg-dump requires a PostgreSQL FORGED_DATABASE_URL")
	}
	dsn, err := cfg.DBDSN()
	if err != nil {
		return nil, err
	}
	// Keep the PostgreSQL password out of the command-line arguments.
	dsn, password, err := splitPGPassword(dsn)
	if err != nil {
		return nil, err
	}
	cmd := exec.CommandContext(ctx, bin, append(args, "--no-password", "--dbname="+dsn)...)
	cmd.Env = os.Environ()
	if password != "" {
		cmd.Env = append(cmd.Env, "PGPASSWORD="+password)
	}
	cmd.Stderr = os.Stderr
	return cmd, nil
}

func runPGDump(ctx context.Context, cfg *config.Config, dst io.Writer, passphrase string) error {
	cmd, err := postgresCommand(ctx, cfg, "pg_dump", "--format=custom", "--no-owner",
		"--exclude-table-data=ci_cache", "--exclude-table-data=ci_cache_blob_deletions")
	if err != nil {
		return err
	}
	dump := func(output io.Writer) error {
		cmd.Stdout = output
		if err := cmd.Run(); err != nil {
			return fmt.Errorf("pg_dump failed: %w", err)
		}
		return nil
	}
	if passphrase == "" {
		return dump(dst)
	}
	return backup.EncryptFromWriter(dst, passphrase, dump)
}

// splitPGPassword strips the password from a postgres:// URL and returns it
// separately so it can be passed through the environment.
func splitPGPassword(dsn string) (string, string, error) {
	u, err := url.Parse(dsn)
	if err != nil {
		return "", "", errors.New("invalid PostgreSQL URL")
	}
	var password string
	if u.User != nil {
		if pw, ok := u.User.Password(); ok {
			password = pw
			u.User = url.User(u.User.Username())
		}
	}
	q := u.Query()
	if q.Has("password") {
		password = q.Get("password")
		q.Del("password")
		u.RawQuery = q.Encode()
	}
	return u.String(), password, nil
}

func writeDataArchive(cfg *config.Config, dst io.Writer, passphrase string, skip []string) error {
	if passphrase == "" {
		return backupTo(cfg, dst, skip)
	}
	return backup.EncryptFromWriter(dst, passphrase, func(w io.Writer) error {
		return backupTo(cfg, w, skip)
	})
}

// backupTo writes a tar.gz of cfg.DataDir, omitting the scheduler's backups
// and the paths of any outputs created by this invocation.
func backupTo(cfg *config.Config, dst io.Writer, skip []string) error {
	snapshot := backup.Snapshotter{DataDir: cfg.DataDir, BackupsDir: cfg.BackupsDir(), Postgres: cfg.UsesPostgres()}
	return snapshot.WriteDataArchive(context.Background(), dst, skip)
}

// Restore extracts a tar.gz (optionally encrypted) produced by `forged backup`
// into the configured data dir. Refuses to overwrite a non-empty data dir unless --force.
func runRestore(args []string) error {
	fs := flag.NewFlagSet("restore", flag.ContinueOnError)
	dataDir := fs.String("data-dir", "", "data directory (default $FORGED_DATA_DIR or .)")
	force := fs.Bool("force", false, "overwrite a non-empty data dir")
	fs.BoolVar(force, "f", false, "shorthand for --force")
	passFile := fs.String("passphrase-file", "", "file holding the decryption passphrase")
	pgDump := fs.Bool("pg-dump", false, "restore a database dump into a fresh PostgreSQL database")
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
	if *pgDump {
		if *force {
			return errors.New("--force only applies to data-directory restore; use an empty PostgreSQL database")
		}
		return restorePGDump(cfg, inPath, pass)
	}
	dir := cfg.DataDir
	if !*force {
		entries, err := os.ReadDir(dir)
		if err != nil && !errors.Is(err, os.ErrNotExist) {
			return err
		}
		if len(entries) > 0 {
			return fmt.Errorf("data dir %q is not empty; pass --force to overwrite", dir)
		}
	}
	if _, err := backup.Verify(inPath, pass); err != nil {
		return fmt.Errorf("verify backup before restore: %w", err)
	}
	if err := os.MkdirAll(dir, 0o755); err != nil {
		return err
	}
	if err := restoreFrom(inPath, dir, pass); err != nil {
		return err
	}
	slog.Info("restore complete", "data_dir", dir)
	if cfg.UsesPostgres() {
		fmt.Fprintln(os.Stderr, "Restore PostgreSQL with forged restore --pg-dump, using this snapshot or its standalone dump.")
	}
	return nil
}

func restorePGDump(cfg *config.Config, path, passphrase string) error {
	input, err := backup.OpenPostgresDump(path, passphrase)
	if err != nil {
		return err
	}
	defer input.Close()
	// Managed PostgreSQL instances can provision extensions under an admin
	// role. Their existing comments cannot be changed by the restore role.
	cmd, err := postgresCommand(context.Background(), cfg, "pg_restore", "--format=custom", "--single-transaction", "--exit-on-error", "--no-owner", "--no-privileges", "--no-comments")
	if err != nil {
		return err
	}
	if err := requireEmptyPGDatabase(cfg); err != nil {
		return err
	}
	cmd.Stdin = input
	if err := cmd.Run(); err != nil {
		return fmt.Errorf("pg_restore failed: %w", err)
	}
	slog.Info("PostgreSQL restore complete", "archive", path)
	return nil
}

func requireEmptyPGDatabase(cfg *config.Config) error {
	ctx := context.Background()
	dsn, err := cfg.PostgresDSN()
	if err != nil {
		return err
	}
	conn, err := pgx.Connect(ctx, dsn)
	if err != nil {
		return fmt.Errorf("connect to PostgreSQL restore target: %w", err)
	}
	defer func() { _ = conn.Close(ctx) }()
	var populated bool
	// A newly provisioned database may already have the citext extension.
	err = conn.QueryRow(ctx, `SELECT EXISTS (
		SELECT 1 FROM pg_class c JOIN pg_namespace n ON n.oid = c.relnamespace
		WHERE n.nspname NOT IN ('pg_catalog', 'information_schema') AND n.nspname NOT LIKE 'pg\_%'
		AND NOT EXISTS (SELECT 1 FROM pg_depend d WHERE d.classid = 'pg_class'::regclass
			AND d.objid = c.oid AND d.deptype = 'e')
	)`).Scan(&populated)
	if err != nil {
		return fmt.Errorf("inspect PostgreSQL restore target: %w", err)
	}
	if populated {
		return errors.New("PostgreSQL restore target must be a fresh, empty database")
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
	root, err := os.OpenRoot(dir)
	if err != nil {
		return err
	}
	defer root.Close()
	gr, err := gzip.NewReader(in)
	if err != nil {
		return fmt.Errorf("%s: not a gzip archive: %w", inPath, err)
	}
	defer gr.Close()
	tr := tar.NewReader(gr)
	for {
		hdr, err := tr.Next()
		if err == io.EOF {
			// Consume the gzip trailer and the encrypted stream terminator.
			if _, err := io.Copy(io.Discard, gr); err != nil {
				return err
			}
			_, err := io.Copy(io.Discard, in)
			return err
		}
		if err != nil {
			return err
		}
		name := filepath.Clean(hdr.Name)
		if !filepath.IsLocal(name) || backup.IsPostgresDumpEntry(name) {
			continue
		}
		perm := os.FileMode(hdr.Mode).Perm()
		switch hdr.Typeflag {
		case tar.TypeDir:
			if err := root.MkdirAll(name, perm|0o700); err != nil {
				return err
			}
		case tar.TypeReg:
			if err := root.MkdirAll(filepath.Dir(name), 0o755); err != nil {
				return err
			}
			f, err := root.OpenFile(name, os.O_WRONLY|os.O_CREATE|os.O_TRUNC, perm)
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
