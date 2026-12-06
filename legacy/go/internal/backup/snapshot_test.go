package backup

import (
	"archive/tar"
	"compress/gzip"
	"context"
	"database/sql"
	"errors"
	"io"
	"os"
	"path/filepath"
	"testing"

	_ "modernc.org/sqlite"
)

func TestSnapshotIncludesSharedRepositorySymlinkContents(t *testing.T) {
	data, repos, backups := t.TempDir(), t.TempDir(), t.TempDir()
	if err := os.Symlink(repos, filepath.Join(data, "repos")); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(repos, "payload"), []byte("shared repository bytes"), 0o600); err != nil {
		t.Fatal(err)
	}
	key := filepath.Join(t.TempDir(), "key")
	if err := os.WriteFile(key, []byte("fixture key"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.Symlink(key, filepath.Join(data, ".internal_token")); err != nil {
		t.Fatal(err)
	}
	path, err := (Snapshotter{DataDir: data, BackupsDir: backups}).Create(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	entries := readSnapshotEntries(t, path, "")
	if string(entries["repos/payload"]) != "shared repository bytes" {
		t.Fatal("backup omitted the shared repository")
	}
	if string(entries[".internal_token"]) != "fixture key" {
		t.Fatal("backup omitted the shared internal key")
	}
}

func TestSnapshotIncludesEncryptedPostgresDumpInOneArchive(t *testing.T) {
	data := t.TempDir()
	dir := filepath.Join(data, "backups")
	if err := os.WriteFile(filepath.Join(data, "forged.db"), []byte("old database after cutover"), 0o600); err != nil {
		t.Fatal(err)
	}
	if err := os.WriteFile(filepath.Join(data, ".internal_token"), []byte("fixture-ci-key"), 0o600); err != nil {
		t.Fatal(err)
	}
	const dump = "PGDMP fixture database dump"
	snapshot := Snapshotter{
		DataDir: data, BackupsDir: dir, Passphrase: "fixture passphrase", Postgres: true,
		DumpPostgres: func(_ context.Context, dst io.Writer) error {
			_, err := io.WriteString(dst, dump)
			return err
		},
	}
	path, err := snapshot.Create(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	entries, err := os.ReadDir(dir)
	if err != nil || len(entries) != 2 || entries[0].Name() != backupLockName || entries[1].Name() != filepath.Base(path) || !IsEncrypted(path) {
		t.Fatalf("expected one encrypted archive, got %v (%v)", entries, err)
	}
	if _, err := Verify(path, snapshot.Passphrase); err != nil {
		t.Fatal(err)
	}
	database, err := OpenPostgresDump(path, snapshot.Passphrase)
	if err != nil {
		t.Fatal(err)
	}
	defer database.Close()
	got, err := io.ReadAll(database)
	if err != nil || string(got) != dump {
		t.Fatalf("database payload = %q, err = %v", got, err)
	}
	archive := readSnapshotEntries(t, path, snapshot.Passphrase)
	if _, exists := archive["forged.db"]; exists {
		t.Fatal("copied the pre-cutover SQLite database into the PostgreSQL snapshot")
	}
	if got := string(archive[".internal_token"]); got != "fixture-ci-key" {
		t.Fatalf("internal token = %q", got)
	}
	if _, err := OpenPostgresDump(path, "wrong passphrase"); err == nil {
		t.Fatal("opened the database dump with an incorrect passphrase")
	}
	info, err := os.Stat(path)
	if err != nil {
		t.Fatal(err)
	}
	if err := os.Truncate(path, info.Size()-1); err != nil {
		t.Fatal(err)
	}
	if _, err := OpenPostgresDump(path, snapshot.Passphrase); err == nil {
		t.Fatal("opened a dump from an incomplete outer archive")
	}
}

func TestSnapshotRetainsNoArchiveWhenPostgresDumpFails(t *testing.T) {
	data := t.TempDir()
	dir := filepath.Join(data, "backups")
	dumpErr := errors.New("database dump failed")
	snapshot := Snapshotter{
		DataDir: data, BackupsDir: dir, Postgres: true,
		DumpPostgres: func(_ context.Context, dst io.Writer) error {
			if _, err := io.WriteString(dst, "partial dump"); err != nil {
				return err
			}
			return dumpErr
		},
	}
	if _, err := snapshot.Create(t.Context()); !errors.Is(err, dumpErr) {
		t.Fatalf("Create = %v, expected dump failure", err)
	}
	if entries, err := os.ReadDir(dir); err != nil || len(entries) != 1 || entries[0].Name() != backupLockName {
		t.Fatalf("failed backup left files %v, err = %v", entries, err)
	}
}

func TestSnapshotCapturesCommittedSQLiteWALIntoStandaloneDatabase(t *testing.T) {
	data := t.TempDir()
	db, err := sql.Open("sqlite", filepath.Join(data, "forged.db"))
	if err != nil {
		t.Fatal(err)
	}
	defer db.Close()
	if _, err := db.Exec(`PRAGMA journal_mode=WAL; PRAGMA wal_autocheckpoint=0;
		CREATE TABLE fixture (value INTEGER); INSERT INTO fixture VALUES (42);
		CREATE TABLE ci_cache (id INTEGER); INSERT INTO ci_cache VALUES (1);
		CREATE TABLE ci_cache_blob_deletions (id INTEGER); INSERT INTO ci_cache_blob_deletions VALUES (2);
		CREATE TRIGGER enqueue_cache_delete AFTER DELETE ON ci_cache
		BEGIN INSERT INTO ci_cache_blob_deletions VALUES (OLD.id); END`); err != nil {
		t.Fatal(err)
	}
	if _, err := os.Stat(filepath.Join(data, "forged.db-wal")); err != nil {
		t.Fatal(err)
	}
	snapshot := Snapshotter{DataDir: data, BackupsDir: filepath.Join(data, "backups"), SQLitePath: filepath.Join(data, "forged.db")}
	path, err := snapshot.Create(t.Context())
	if err != nil {
		t.Fatal(err)
	}
	entries := readSnapshotEntries(t, path, "")
	for _, name := range []string{"forged.db-wal", "forged.db-shm", "forged.db-journal"} {
		if _, exists := entries[name]; exists {
			t.Fatalf("archived live SQLite sidecar %s", name)
		}
	}
	restoredPath := filepath.Join(t.TempDir(), "forged.db")
	if err := os.WriteFile(restoredPath, entries["forged.db"], 0o600); err != nil {
		t.Fatal(err)
	}
	restored, err := sql.Open("sqlite", restoredPath)
	if err != nil {
		t.Fatal(err)
	}
	defer restored.Close()
	var got int
	if err := restored.QueryRow(`SELECT value FROM fixture`).Scan(&got); err != nil || got != 42 {
		t.Fatalf("restored value = %d, err = %v", got, err)
	}
	for _, table := range []string{"ci_cache", "ci_cache_blob_deletions"} {
		if err := restored.QueryRow(`SELECT COUNT(*) FROM ` + table).Scan(&got); err != nil || got != 0 {
			t.Fatalf("restored %s rows = %d, err = %v", table, got, err)
		}
		if err := db.QueryRow(`SELECT COUNT(*) FROM ` + table).Scan(&got); err != nil || got != 1 {
			t.Fatalf("live %s rows = %d, err = %v", table, got, err)
		}
	}
}

func readSnapshotEntries(t *testing.T, path, passphrase string) map[string][]byte {
	t.Helper()
	file, _, err := OpenArchive(path, passphrase)
	if err != nil {
		t.Fatal(err)
	}
	defer file.Close()
	gz, err := gzip.NewReader(file)
	if err != nil {
		t.Fatal(err)
	}
	defer gz.Close()
	entries := make(map[string][]byte)
	tr := tar.NewReader(gz)
	for {
		header, err := tr.Next()
		if errors.Is(err, io.EOF) {
			return entries
		}
		if err != nil {
			t.Fatal(err)
		}
		data, err := io.ReadAll(tr)
		if err != nil {
			t.Fatal(err)
		}
		entries[header.Name] = data
	}
}
