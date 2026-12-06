package backup

import (
	"context"
	"database/sql"
	"fmt"
	"io"
	"net/url"
	"os"
	"path/filepath"

	_ "modernc.org/sqlite"
)

const postgresDumpEntry = ".forged-backup-postgres.pgdump"

func IsPostgresDumpEntry(name string) bool { return name == postgresDumpEntry }

// Snapshotter packages the configured database and the data directory in one
// archive. An external PostgreSQL backup can be used by leaving DumpPostgres nil.
type Snapshotter struct {
	DataDir      string
	BackupsDir   string
	Passphrase   string
	SQLitePath   string
	Postgres     bool
	DumpPostgres func(context.Context, io.Writer) error
}

type snapshotFile struct {
	name   string
	size   int64
	reader io.Reader
}

func (s Snapshotter) prepareDatabase(ctx context.Context, work string) (*snapshotFile, func(), error) {
	if s.DumpPostgres == nil && s.SQLitePath == "" {
		return nil, func() {}, nil
	}
	// Stage beside the archive in a private directory. The PostgreSQL spool
	// is encrypted whenever the final archive is encrypted. SQLite's VACUUM
	// INTO requires a real file, so the database snapshot stays private here.
	var file *os.File
	var err error
	cleanup := func() {
		if file != nil {
			_ = file.Close()
		}
	}
	open := func() (*snapshotFile, error) {
		if s.DumpPostgres != nil {
			file, err = os.OpenFile(filepath.Join(work, "database"), os.O_CREATE|os.O_EXCL|os.O_RDWR, 0o600)
			if err != nil {
				return nil, err
			}
			return s.spoolPostgres(ctx, file)
		}
		path := filepath.Join(work, "forged.db")
		if err := snapshotSQLite(ctx, s.SQLitePath, path); err != nil {
			return nil, fmt.Errorf("snapshot SQLite: %w", err)
		}
		file, err = os.Open(path)
		if err != nil {
			return nil, err
		}
		info, err := file.Stat()
		if err != nil {
			return nil, err
		}
		return &snapshotFile{name: "forged.db", size: info.Size(), reader: file}, nil
	}
	entry, err := open()
	if err != nil {
		cleanup()
		return nil, nil, err
	}
	return entry, cleanup, nil
}

func snapshotSQLite(ctx context.Context, current, snapshot string) error {
	path, err := filepath.Abs(current)
	if err != nil {
		return err
	}
	uri := url.URL{Scheme: "file", Path: path, RawQuery: "mode=ro&_pragma=busy_timeout(5000)"}
	db, err := sql.Open("sqlite", uri.String())
	if err != nil {
		return err
	}
	defer db.Close()
	if _, err := db.ExecContext(ctx, `VACUUM INTO ?`, snapshot); err != nil {
		return err
	}
	// The archive omits disposable CI cache files. Keep their rows out of
	// the copied database so a restore starts with an accurate storage total.
	copyDB, err := sql.Open("sqlite", snapshot)
	if err != nil {
		return err
	}
	defer copyDB.Close()
	tx, err := copyDB.BeginTx(ctx, nil)
	if err != nil {
		return err
	}
	defer tx.Rollback()
	for _, table := range []string{"ci_cache", "ci_cache_blob_deletions"} {
		var exists bool
		if err := tx.QueryRowContext(ctx, `SELECT EXISTS (
			SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?)`, table).Scan(&exists); err != nil {
			return err
		}
		if exists {
			if _, err := tx.ExecContext(ctx, `DELETE FROM `+table); err != nil {
				return err
			}
		}
	}
	return tx.Commit()
}

func (s Snapshotter) spoolPostgres(ctx context.Context, file *os.File) (*snapshotFile, error) {
	var size int64
	dump := func(dst io.Writer) error {
		writer := countingWriter{dest: dst, size: &size}
		return s.DumpPostgres(ctx, writer)
	}
	var err error
	if s.Passphrase != "" {
		err = EncryptFromWriter(file, s.Passphrase, dump)
	} else {
		err = dump(file)
	}
	if err != nil {
		return nil, fmt.Errorf("snapshot PostgreSQL: %w", err)
	}
	if _, err := file.Seek(0, io.SeekStart); err != nil {
		return nil, err
	}
	reader, _, err := ArchiveReader(file, s.Passphrase)
	if err != nil {
		return nil, err
	}
	database, err := postgresDumpReader(reader)
	if err != nil {
		return nil, err
	}
	return &snapshotFile{name: postgresDumpEntry, size: size, reader: database}, nil
}

type countingWriter struct {
	dest io.Writer
	size *int64
}

func (w countingWriter) Write(data []byte) (int, error) {
	n, err := w.dest.Write(data)
	*w.size += int64(n)
	return n, err
}

type snapshotReader struct {
	ctx    context.Context
	source io.Reader
}

func (r snapshotReader) Read(data []byte) (int, error) {
	if err := r.ctx.Err(); err != nil {
		return 0, err
	}
	return r.source.Read(data)
}
