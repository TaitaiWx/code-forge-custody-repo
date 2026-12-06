package main

import (
	"context"
	"io"
	"os"
	"path/filepath"
	"strings"
	"testing"

	"github.com/fengwenxuan/forged/internal/backup"
	"github.com/fengwenxuan/forged/internal/store"
)

// runCLI mimics main(): sets os.Args (peekDataDir reads it) and hands the
// subcommand the args with --data-dir stripped, exactly as main() does.
func runCLI(t *testing.T, fn func([]string) error, argv ...string) error {
	t.Helper()
	old := os.Args
	os.Args = append([]string{"forged"}, argv...)
	defer func() { os.Args = old }()
	return fn(stripDataDirFlag(os.Args[2:]))
}

// isolateEnv points FORGED_DATA_DIR at a decoy dir so a test fails loudly if
// a command ignores --data-dir and falls back to the environment.
func isolateEnv(t *testing.T) string {
	t.Helper()
	decoy := t.TempDir()
	t.Setenv("FORGED_DATA_DIR", decoy)
	t.Setenv("FORGED_BACKUP_PASSPHRASE", "")
	t.Setenv("FORGED_DB_DRIVER", "")
	t.Setenv("FORGED_DATABASE_URL", "")
	return decoy
}

// seedDataDir creates a real migrated forged.db with one user plus a repo file.
func seedDataDir(t *testing.T) string {
	t.Helper()
	dir := t.TempDir()
	st, err := store.Open(filepath.Join(dir, "forged.db"))
	if err != nil {
		t.Fatal(err)
	}
	ctx := context.Background()
	if err := st.Migrate(ctx); err != nil {
		t.Fatal(err)
	}
	if _, err := st.CreateUser(ctx, "carol", "carol@example.com", "carol-password-1", false); err != nil {
		t.Fatal(err)
	}
	st.Close()
	if err := os.MkdirAll(filepath.Join(dir, "repos", "carol", "app.git"), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(dir, "repos", "carol", "app.git", "HEAD"), []byte("ref: refs/heads/main\n"), 0o644); err != nil {
		t.Fatal(err)
	}
	return dir
}

// assertRestored checks the restored data dir holds the seeded user + repo.
func assertRestored(t *testing.T, dir string) {
	t.Helper()
	head, err := os.ReadFile(filepath.Join(dir, "repos", "carol", "app.git", "HEAD"))
	if err != nil || string(head) != "ref: refs/heads/main\n" {
		t.Fatalf("repo file not restored: %q %v", head, err)
	}
	st, err := store.Open(filepath.Join(dir, "forged.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer st.Close()
	u, err := st.GetUserByUsername(context.Background(), "carol")
	if err != nil || u == nil || u.Email != "carol@example.com" {
		t.Fatalf("user not restored: %+v %v", u, err)
	}
}

func TestBackupRestore_HonorDataDirFlag(t *testing.T) {
	decoy := isolateEnv(t)
	src := seedDataDir(t)
	artifact := filepath.Join("artifacts", "p1", "j2", "build.txt")
	if err := os.MkdirAll(filepath.Dir(filepath.Join(src, artifact)), 0o755); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(src, artifact), []byte("stored artifact"), 0o600); err != nil {
		t.Fatal(err)
	}
	out := filepath.Join(t.TempDir(), "snap.tar.gz")
	dst := filepath.Join(t.TempDir(), "restored")

	// Both flag spellings, flag before and after the positional argument.
	if err := runCLI(t, runBackup, "backup", "--data-dir", src, out); err != nil {
		t.Fatalf("backup: %v", err)
	}
	if err := runCLI(t, runRestore, "restore", out, "--data-dir="+dst); err != nil {
		t.Fatalf("restore: %v", err)
	}
	assertRestored(t, dst)
	if got, err := os.ReadFile(filepath.Join(dst, artifact)); string(got) != "stored artifact" || err != nil {
		t.Fatalf("CI artifact = %q, err = %v", got, err)
	}
	if entries, _ := os.ReadDir(decoy); len(entries) != 0 {
		t.Fatalf("FORGED_DATA_DIR decoy was touched: %v", entries)
	}

	// Non-empty target without --force is refused; with --force it works.
	err := runCLI(t, runRestore, "restore", "--data-dir", dst, out)
	if err == nil || !strings.Contains(err.Error(), "not empty") {
		t.Fatalf("restore into non-empty dir: %v", err)
	}
	if err := runCLI(t, runRestore, "restore", "--data-dir", dst, out, "--force"); err != nil {
		t.Fatalf("restore --force: %v", err)
	}
}

func TestRestoreRefusesDirectoryWithOnlyInternalToken(t *testing.T) {
	isolateEnv(t)
	src := seedDataDir(t)
	if err := os.WriteFile(filepath.Join(src, ".internal_token"), []byte("archive key"), 0o600); err != nil {
		t.Fatal(err)
	}
	out := filepath.Join(t.TempDir(), "snapshot.tar.gz")
	if err := runCLI(t, runBackup, "backup", "--data-dir", src, out); err != nil {
		t.Fatal(err)
	}
	target := t.TempDir()
	key := filepath.Join(target, ".internal_token")
	if err := os.WriteFile(key, []byte("existing key"), 0o600); err != nil {
		t.Fatal(err)
	}
	err := runCLI(t, runRestore, "restore", "--data-dir", target, out)
	if err == nil || !strings.Contains(err.Error(), "not empty") {
		t.Fatalf("restore should require --force for existing data, err = %v", err)
	}
	if contents, err := os.ReadFile(key); err != nil || string(contents) != "existing key" {
		t.Fatalf("existing key was modified, err = %v", err)
	}
}

func TestRestoreAcceptsArchiveWithSetgidDirectory(t *testing.T) {
	isolateEnv(t)
	src := seedDataDir(t)
	repo := filepath.Join(src, "repos", "carol", "app.git")
	if err := os.Chmod(repo, 0o755|os.ModeSetgid); err != nil {
		t.Fatal(err)
	}
	if info, err := os.Stat(repo); err != nil || info.Mode()&os.ModeSetgid == 0 {
		t.Fatalf("setgid fixture could not be created, err = %v", err)
	}
	out := filepath.Join(t.TempDir(), "snapshot.tar.gz")
	if err := runCLI(t, runBackup, "backup", "--data-dir", src, out); err != nil {
		t.Fatal(err)
	}
	target := filepath.Join(t.TempDir(), "restored")
	if err := runCLI(t, runRestore, "restore", "--data-dir", target, out); err != nil {
		t.Fatal(err)
	}
	assertRestored(t, target)
}

func TestBackup_MissingDataDirIsAnError(t *testing.T) {
	isolateEnv(t)
	missing := filepath.Join(t.TempDir(), "nope")
	err := runCLI(t, runBackup, "backup", "--data-dir="+missing, filepath.Join(t.TempDir(), "x.tar.gz"))
	if err == nil || !strings.Contains(err.Error(), "does not exist") {
		t.Fatalf("err = %v", err)
	}
}

// Scheduled/admin backups with FORGED_BACKUP_PASSPHRASE produce .tar.gz.enc;
// `forged restore` must decrypt them.
func TestRestore_EncryptedScheduledBackupRoundTrip(t *testing.T) {
	isolateEnv(t)
	src := seedDataDir(t)
	enc, err := backup.CreateEncrypted(context.Background(), src, filepath.Join(src, "backups"), "correct horse")
	if err != nil {
		t.Fatal(err)
	}
	if !strings.HasSuffix(enc, ".tar.gz.enc") {
		t.Fatalf("expected .tar.gz.enc, got %s", enc)
	}

	// No passphrase anywhere: clear error.
	dst := filepath.Join(t.TempDir(), "r")
	err = runCLI(t, runRestore, "restore", "--data-dir", dst, enc)
	if err == nil || !strings.Contains(err.Error(), "FORGED_BACKUP_PASSPHRASE") {
		t.Fatalf("missing passphrase: %v", err)
	}

	// Wrong passphrase via --passphrase-file: clear error.
	pf := filepath.Join(t.TempDir(), "pass")
	if err := os.WriteFile(pf, []byte("wrong\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	err = runCLI(t, runRestore, "restore", "--data-dir", dst, "--force", "--passphrase-file", pf, enc)
	if err == nil || !strings.Contains(err.Error(), "wrong passphrase") {
		t.Fatalf("wrong passphrase: %v", err)
	}

	// Right passphrase via env.
	dst2 := filepath.Join(t.TempDir(), "r2")
	t.Setenv("FORGED_BACKUP_PASSPHRASE", "correct horse")
	if err := runCLI(t, runRestore, "restore", "--data-dir", dst2, enc); err != nil {
		t.Fatalf("restore: %v", err)
	}
	assertRestored(t, dst2)
}

func TestBackupEncryptFlag_RoundTripWithPassphraseFile(t *testing.T) {
	isolateEnv(t)
	src := seedDataDir(t)
	pf := filepath.Join(t.TempDir(), "pass")
	if err := os.WriteFile(pf, []byte("file-pass\n"), 0o600); err != nil {
		t.Fatal(err)
	}
	out := filepath.Join(t.TempDir(), "snap.tar.gz")
	if err := runCLI(t, runBackup, "backup", "--data-dir", src, "--encrypt", "--passphrase-file", pf, out); err != nil {
		t.Fatalf("backup: %v", err)
	}
	if _, err := os.Stat(out); !os.IsNotExist(err) {
		t.Fatalf("plaintext archive left behind: %v", err)
	}
	if !backup.IsEncrypted(out + ".enc") {
		t.Fatal("output is not encrypted")
	}
	dst := filepath.Join(t.TempDir(), "r")
	if err := runCLI(t, runRestore, "restore", "--data-dir", dst, "--passphrase-file", pf, out+".enc"); err != nil {
		t.Fatalf("restore: %v", err)
	}
	assertRestored(t, dst)

	// --encrypt without any passphrase is refused up front.
	err := runCLI(t, runBackup, "backup", "--data-dir", src, "--encrypt", filepath.Join(t.TempDir(), "y.tar.gz"))
	if err == nil || !strings.Contains(err.Error(), "passphrase") {
		t.Fatalf("--encrypt without passphrase: %v", err)
	}
}

func TestBackup_PostgresMode(t *testing.T) {
	isolateEnv(t)
	src := t.TempDir()
	if err := os.WriteFile(filepath.Join(src, ".internal_token"), []byte("tok"), 0o600); err != nil {
		t.Fatal(err)
	}
	// SQLite mode: --pg-dump is a usage error.
	err := runCLI(t, runBackup, "backup", "--data-dir", src, "--pg-dump", filepath.Join(t.TempDir(), "a.tar.gz"))
	if err == nil || !strings.Contains(err.Error(), "FORGED_DB_DRIVER=postgres") {
		t.Fatalf("--pg-dump in sqlite mode: %v", err)
	}

	t.Setenv("FORGED_DB_DRIVER", "postgres")
	t.Setenv("FORGED_DATABASE_URL", "postgres://forged@127.0.0.1:1/forged?sslmode=disable")
	// Without --pg-dump the file archive is still written (with a warning).
	out := filepath.Join(t.TempDir(), "b.tar.gz")
	if err := runCLI(t, runBackup, "backup", "--data-dir", src, out); err != nil {
		t.Fatalf("postgres-mode backup: %v", err)
	}
	if _, err := os.Stat(out); err != nil {
		t.Fatal(err)
	}
	// --pg-dump with no pg_dump on PATH fails clearly.
	t.Setenv("PATH", t.TempDir())
	err = runCLI(t, runBackup, "backup", "--data-dir", src, "--pg-dump", filepath.Join(t.TempDir(), "c.tar.gz"))
	if err == nil || !strings.Contains(err.Error(), "pg_dump not found") {
		t.Fatalf("--pg-dump without pg_dump: %v", err)
	}
}

func TestBackup_PostgresEncryptsBothOutputs(t *testing.T) {
	isolateEnv(t)
	src := t.TempDir()
	t.Setenv("FORGED_DATABASE_URL", "postgres://forged@127.0.0.1:1/forged?sslmode=disable")
	t.Setenv("FORGED_BACKUP_PASSPHRASE", "backup-secret")
	binDir := t.TempDir()
	t.Setenv("PATH", binDir)
	dump := "#!/bin/sh\nprintf '%s' 'PGDMP secret database content'\n"
	if err := os.WriteFile(filepath.Join(binDir, "pg_dump"), []byte(dump), 0o700); err != nil {
		t.Fatal(err)
	}
	outDir := t.TempDir()
	out := filepath.Join(outDir, "snap.tar.gz")
	if err := runCLI(t, runBackup, "backup", "--data-dir", src, "--encrypt", "--pg-dump", out+".enc"); err != nil {
		t.Fatal(err)
	}
	entries, err := os.ReadDir(outDir)
	if err != nil || len(entries) != 2 {
		t.Fatalf("expected only two encrypted outputs: %v %v", entries, err)
	}
	for _, path := range []string{out + ".enc", out + ".pgdump.enc"} {
		if !backup.IsEncrypted(path) {
			t.Fatalf("missing encryption header in %s", path)
		}
	}
	r, _, err := backup.OpenArchive(out+".pgdump.enc", "backup-secret")
	if err != nil {
		t.Fatal(err)
	}
	defer r.Close()
	data, err := io.ReadAll(r)
	if string(data) != "PGDMP secret database content" || err != nil {
		t.Fatalf("decrypted dump = %q, %v", data, err)
	}

	if err := os.WriteFile(filepath.Join(binDir, "pg_dump"), []byte(dump+"exit 1\n"), 0o700); err != nil {
		t.Fatal(err)
	}
	if err := runCLI(t, runBackup, "backup", "--data-dir", src, "--encrypt", "--pg-dump", filepath.Join(outDir, "failed.tar.gz")); err == nil {
		t.Fatal("accepted PostgreSQL client failure")
	}
	if entries, err := os.ReadDir(outDir); err != nil || len(entries) != 2 {
		t.Fatalf("failed backup left files behind: %v %v", entries, err)
	}
}

func TestCLIConfig_DataDirFlagBeatsEnv(t *testing.T) {
	isolateEnv(t)
	want := t.TempDir()
	old := os.Args
	defer func() { os.Args = old }()

	os.Args = []string{"forged", "user", "list", "--data-dir", want}
	if got := cliConfig().DataDir; got != want {
		t.Fatalf("cliConfig().DataDir = %q, want %q", got, want)
	}
	if got := resolveDataDir("/explicit"); got != "/explicit" {
		t.Fatalf("own flag value must win, got %q", got)
	}
	os.Args = []string{"forged", "doctor", "-data-dir=" + want}
	if got := resolveDataDir(""); got != want {
		t.Fatalf("resolveDataDir = %q, want %q", got, want)
	}
	os.Args = []string{"forged", "user", "list"}
	if got := cliConfig().DataDir; got != os.Getenv("FORGED_DATA_DIR") {
		t.Fatalf("without flag, env must apply: %q", got)
	}
}

func TestStripDataDirFlag(t *testing.T) {
	args := []string{"in.tar.gz", "--force"}
	if got := stripDataDirFlag([]string{"--data-dir", "/x", "in.tar.gz", "--data-dir=/y", "--force"}); strings.Join(got, " ") != strings.Join(args, " ") {
		t.Fatalf("stripDataDirFlag = %v", got)
	}
}
