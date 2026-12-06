package main

import (
	"context"
	"flag"
	"fmt"
	"log/slog"
	"os"
	"os/signal"
	"path/filepath"
	"strconv"
	"strings"
	"syscall"

	"github.com/fengwenxuan/forged/internal/config"
	gitsvc "github.com/fengwenxuan/forged/internal/git"
	"github.com/fengwenxuan/forged/internal/store"
	"github.com/fengwenxuan/forged/internal/sysinfo"
	"github.com/fengwenxuan/forged/internal/version"
)

// logBuf is the in-memory ring of recent log lines exposed via the admin
// "system → logs" panel. Initialized in main() and read by HTTP handlers.
var logBuf = sysinfo.NewLogBuffer(500)

const usage = `forged - self-hosted code platform (https://github.com/fengwenxuan/forged)

Quickstart (first time):
  $ forged serve                 # auto-creates ./forged.db on first run
  open http://localhost:8080      # finish first-time setup in the browser

Or for a permanent install (Linux + systemd):
  $ sudo forged install --yes    # creates user, copies binary, enables service
  $ sudo systemctl start forged
  open http://<host>:8080

All commands:
  forged serve                   Run HTTP + SSH servers (auto-init data dir)
  forged init                    Initialize data dir + admin user (CLI prompt)
  forged user add <name>         Create a new user (interactive password prompt)
  forged user list               List all users
  forged user delete <name>      Delete a user
  forged user passwd <name>      Set a user's password
  forged user disable <name>     Soft-delete (cascades to repos; recoverable from trash)
  forged user enable <name>      Restore a disabled user
  forged user quota <name> <sz>  Set per-user disk quota (e.g. 5GB, 0=unlimited)
  forged repo list               List all repos
  forged repo delete <owner>/<name>   Delete a repo (and on-disk data)
  forged repo archive <owner>/<name>     Archive (read-only)
  forged repo unarchive <owner>/<name>   Un-archive
  forged repo transfer <owner>/<name> <new-owner>   Move ownership
  forged audit tail [-n=50]      Print recent audit events
  forged saml-keygen [--out=.]   Generate SP cert + key for SAML SSO
  forged replicate <url>         Wrap Litestream to replicate forged.db (HA)
  forged backup <out.tar.gz>     Snapshot data dir (db + repos + assets) to a tar.gz (--encrypt, --pg-dump; see backup -h)
  forged restore <in.tar.gz>     Restore from a backup, plain or .tar.gz.enc (refuses non-empty data dir without --force)
  forged migrate-objects        Move LFS, CI artifacts and release assets between local storage and S3
  forged restore --pg-dump <in.pgdump[.enc]>  Restore a database dump into a fresh PostgreSQL database
  forged migrate-db              Copy a stopped SQLite instance into a fresh PostgreSQL database
  forged doctor                  Sanity-check the install (DB, dirs, ports, deps)
  forged install                 Linux-only: install as a systemd service (sudo required)
  forged self-test               Smoke test: start, ping /api/health, exit
  forged version                 Print version

Every command that reads the data dir accepts --data-dir=DIR (same as
FORGED_DATA_DIR; the flag wins).

Environment / flags (serve):
  FORGED_HTTP_ADDR    HTTP listen addr (default :8080)
  FORGED_SSH_ADDR     SSH listen addr (default :2222)
  FORGED_DATA_DIR     Data dir (default .)
  FORGED_BACKUP_PASSPHRASE  Encrypts scheduled/admin backups; decrypts on restore
`

// version is now sourced from the version package so build-time -ldflags
// override is honored consistently in main, /api/health, and /metrics.

func main() {
	inner := slog.NewTextHandler(os.Stderr, &slog.HandlerOptions{Level: slog.LevelInfo})
	logger := slog.New(sysinfo.NewCaptureHandler(inner, logBuf))
	slog.SetDefault(logger)

	if len(os.Args) < 2 {
		// Help text on bare invocation. Exit 0 — help is not an error.
		// (Bare `git`, `kubectl`, `docker` etc. all do the same.)
		fmt.Print(usage)
		return
	}

	cmd := os.Args[1]
	args := os.Args[2:]

	// Admin/CLI subcommands (user/repo/audit/backup/...) all open the store
	// via openStore(), which reads --data-dir via peekDataDir() on os.Args.
	// Strip the flag from `args` so per-subcommand FlagSets don't trip over
	// it. `init` and `serve` have their own --data-dir flag, so they're
	// exempt.
	if cmd != "init" && cmd != "serve" && cmd != "migrate-db" {
		args = stripDataDirFlag(args)
	}

	switch cmd {
	case "git-record-ref-transaction":
		if len(args) != 1 {
			os.Exit(1)
		}
		repoID, _ := strconv.ParseInt(os.Getenv("FORGED_REPO_ID"), 10, 64)
		if err := gitsvc.RecordRefTransaction(os.Getenv("FORGED_REF_JOURNAL"), args[0], os.Getenv("FORGED_PUSH_RECEIVE_ID"), repoID, os.Getenv("FORGED_PUSHER"), os.Stdin); err != nil {
			slog.Error("record Git reference transaction", "err", err)
			os.Exit(1)
		}
	case "git-record-push":
		repoID, _ := strconv.ParseInt(os.Getenv("FORGED_REPO_ID"), 10, 64)
		if err := gitsvc.RecordReceivedPush(os.Getenv("FORGED_PUSH_JOURNAL"), repoID, os.Getenv("FORGED_PUSHER"), os.Stdin); err != nil {
			slog.Error("record received push", "err", err)
			os.Exit(1)
		}
	case "init":
		if err := runInit(args); err != nil {
			slog.Error("init failed", "err", err)
			os.Exit(1)
		}
	case "serve":
		if err := runServe(args); err != nil {
			slog.Error("serve failed", "err", err)
			os.Exit(1)
		}
	case "user":
		if err := runUser(args); err != nil {
			slog.Error("user command failed", "err", err)
			os.Exit(1)
		}
	case "repo":
		if err := runRepo(args); err != nil {
			slog.Error("repo command failed", "err", err)
			os.Exit(1)
		}
	case "backup":
		if err := runBackup(args); err != nil {
			slog.Error("backup failed", "err", err)
			os.Exit(1)
		}
	case "restore":
		if err := runRestore(args); err != nil {
			slog.Error("restore failed", "err", err)
			os.Exit(1)
		}
	case "migrate-db":
		if err := runMigrateDB(args); err != nil {
			slog.Error("database migration failed", "err", err)
			os.Exit(1)
		}
	case "migrate-objects":
		if err := runMigrateObjects(args); err != nil {
			slog.Error("object migration failed", "err", err)
			os.Exit(1)
		}
	case "doctor":
		if err := runDoctor(args); err != nil {
			slog.Error("doctor failed", "err", err)
			os.Exit(1)
		}
	case "install":
		if err := runInstall(args); err != nil {
			slog.Error("install failed", "err", err)
			os.Exit(1)
		}
	case "self-test":
		if err := runSelfTest(args); err != nil {
			slog.Error("self-test failed", "err", err)
			os.Exit(1)
		}
	case "audit":
		if len(args) < 1 || args[0] != "tail" {
			fmt.Fprintln(os.Stderr, "usage: forged audit tail [-n=50] [-since=...] [-action=...]")
			os.Exit(1)
		}
		if err := runAuditTail(args[1:]); err != nil {
			slog.Error("audit tail failed", "err", err)
			os.Exit(1)
		}
	case "saml-keygen":
		if err := runSAMLKeygen(args); err != nil {
			slog.Error("saml-keygen failed", "err", err)
			os.Exit(1)
		}
	case "replicate":
		if err := runReplicate(args); err != nil {
			slog.Error("replicate failed", "err", err)
			os.Exit(1)
		}
	case "version", "-v", "--version":
		fmt.Printf("forged %s\n", version.Version)
	case "help", "-h", "--help":
		fmt.Print(usage)
	default:
		fmt.Fprintf(os.Stderr, "unknown command: %s\n\n%s", cmd, usage)
		os.Exit(1)
	}
}

func runInit(args []string) error {
	fs := flag.NewFlagSet("init", flag.ExitOnError)
	dataDir := fs.String("data-dir", ".", "data directory")
	adminUser := fs.String("admin", "admin", "initial admin username")
	adminEmail := fs.String("email", "admin@localhost", "initial admin email")
	_ = fs.Parse(args)

	cfg := config.Default()
	cfg.DataDir = *dataDir
	// The database backend is still taken from the environment so
	// `forged init` seeds the same database `forged serve` will use.
	env := config.FromEnv()
	cfg.DBDriver, cfg.DatabaseURL = env.DBDriver, env.DatabaseURL

	if err := cfg.EnsureDirs(); err != nil {
		return fmt.Errorf("ensure dirs: %w", err)
	}

	st, err := openConfiguredStore(cfg)
	if err != nil {
		return fmt.Errorf("open db: %w", err)
	}
	defer st.Close()

	if err := st.Migrate(context.Background()); err != nil {
		return fmt.Errorf("migrate: %w", err)
	}

	password, err := promptPassword(fmt.Sprintf("Set password for admin user %q: ", *adminUser))
	if err != nil {
		return fmt.Errorf("read password: %w", err)
	}

	uid, err := st.CreateInitialAdmin(context.Background(), *adminUser, *adminEmail, password)
	if err != nil {
		return fmt.Errorf("create admin: %w", err)
	}

	slog.Info("forged initialized",
		"data_dir", cfg.DataDir,
		"db", dbLabel(cfg),
		"repos_dir", cfg.ReposDir(),
		"admin_user", *adminUser,
		"admin_id", uid,
	)
	fmt.Println("\nNext: ./forged serve")
	return nil
}

func runServe(args []string) error {
	fs := flag.NewFlagSet("serve", flag.ExitOnError)
	httpAddr := fs.String("http", "", "HTTP listen addr (default :8080 or $FORGED_HTTP_ADDR)")
	sshAddr := fs.String("ssh", "", "SSH listen addr (default :2222 or $FORGED_SSH_ADDR)")
	dataDir := fs.String("data-dir", "", "data directory (default . or $FORGED_DATA_DIR)")
	_ = fs.Parse(args)

	cfg := config.FromEnv()
	if *httpAddr != "" {
		cfg.HTTPAddr = *httpAddr
	}
	if *sshAddr != "" {
		cfg.SSHAddr = *sshAddr
	}
	if *dataDir != "" {
		cfg.DataDir = *dataDir
	}
	if err := cfg.Validate(); err != nil {
		return fmt.Errorf("invalid config: %w", err)
	}

	if err := cfg.EnsureDirs(); err != nil {
		return fmt.Errorf("ensure dirs: %w", err)
	}

	st, err := openConfiguredStore(cfg)
	if err != nil {
		return fmt.Errorf("open db: %w", err)
	}
	defer st.Close()

	if err := st.Migrate(context.Background()); err != nil {
		return fmt.Errorf("migrate: %w", err)
	}

	ctx, cancel := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer cancel()

	return runServers(ctx, cfg, st)
}

// openConfiguredStore opens the backend selected by the config: the SQLite
// file under the data dir (default) or Postgres via FORGED_DATABASE_URL.
func openConfiguredStore(cfg *config.Config) (*store.Store, error) {
	if err := requireSlugRepositoryLayout(cfg.ReposDir()); err != nil {
		return nil, err
	}
	dsn, err := cfg.DBDSN()
	if err != nil {
		return nil, err
	}
	return store.Open(dsn)
}

func requireSlugRepositoryLayout(root string) error {
	for _, records := range []string{".forged-layouts", ".forged-repository-publications"} {
		directory := filepath.Join(root, records)
		info, err := os.Lstat(directory)
		if os.IsNotExist(err) {
			continue
		}
		if err != nil {
			return fmt.Errorf("inspect Rust repository layout records: %w", err)
		}
		if !info.IsDir() {
			return fmt.Errorf("invalid Rust repository layout directory: %s", directory)
		}
		entries, err := os.ReadDir(directory)
		if err != nil {
			return fmt.Errorf("read Rust repository layout records: %w", err)
		}
		for _, entry := range entries {
			if strings.HasSuffix(entry.Name(), ".json") {
				return fmt.Errorf("repository ID layout is active or awaiting completion: use the Rust binary for this data directory")
			}
		}
	}
	return nil
}

// dbLabel describes the database for logs without leaking credentials.
func dbLabel(cfg *config.Config) string {
	if cfg.UsesPostgres() {
		return "postgres"
	}
	return cfg.DBPath()
}
