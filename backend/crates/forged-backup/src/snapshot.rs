use std::{
    collections::HashSet,
    fs::File,
    io::{self, Seek, Write},
    path::Path,
};

use anyhow::{Context, Result, ensure};

use crate::{
    POSTGRES_DUMP_ENTRY, archive_reader,
    data::{DatabaseEntry, exclude_path, publish_file, write_archive},
    postgres::write_postgres_dump_measured,
};

pub enum SnapshotDatabase<'a> {
    Sqlite(&'a Path),
    Postgres(Option<&'a str>),
}

/// Publish a scheduled backup archive with its embedded database snapshot.
/// The caller holds the backup volume lock and provides a private workspace
/// on the same filesystem as the archive destination.
pub fn create_scheduled_archive(
    data_dir: &Path,
    output: &Path,
    work: &Path,
    database: SnapshotDatabase<'_>,
    passphrase: &[u8],
    cancelled: impl Fn() -> bool,
) -> Result<()> {
    let root = data_dir
        .canonicalize()
        .context("resolve snapshot data directory")?;
    let mut excluded = HashSet::new();
    let backups = root.join("backups");
    for path in [&backups, output, work] {
        exclude_path(&mut excluded, path)?;
    }
    ensure!(
        !excluded.contains(&root),
        "cannot exclude the entire data directory from a backup"
    );
    let entry = match database {
        SnapshotDatabase::Sqlite(snapshot) => {
            let file = File::open(snapshot).context("open prepared SQLite snapshot")?;
            let size = file.metadata()?.len();
            ensure!(size > 0, "SQLite snapshot is empty");
            Some(DatabaseEntry {
                name: "forged.db",
                size,
                reader: Box::new(file),
            })
        }
        SnapshotDatabase::Postgres(Some(dsn)) => {
            let mut spool =
                tempfile::tempfile_in(work).context("stage embedded PostgreSQL dump")?;
            let size = write_postgres_dump_measured(
                dsn,
                SnapshotWriter {
                    file: &mut spool,
                    cancelled: &cancelled,
                },
                passphrase,
            )?;
            spool.rewind()?;
            let (reader, _) = archive_reader(spool, passphrase)?;
            ensure!(size > 0, "PostgreSQL dump is empty");
            Some(DatabaseEntry {
                name: POSTGRES_DUMP_ENTRY,
                size,
                reader: Box::new(reader),
            })
        }
        SnapshotDatabase::Postgres(None) => None,
    };
    let mut archive = tempfile::NamedTempFile::new_in(work).context("stage scheduled archive")?;
    write_archive(
        SnapshotWriter {
            file: archive.as_file_mut(),
            cancelled: &cancelled,
        },
        &root,
        &excluded,
        true,
        entry,
        passphrase,
    )?;
    archive
        .as_file()
        .sync_all()
        .context("sync scheduled archive")?;
    archive.as_file_mut().rewind()?;
    crate::verify_backup(archive.as_file(), passphrase)
        .context("verify staged scheduled archive")?;
    ensure!(!cancelled(), "scheduled backup stopped");
    ensure!(
        !output.try_exists()?,
        "scheduled backup name already exists"
    );
    publish_file(archive, output)
}

struct SnapshotWriter<'a> {
    file: &'a mut File,
    cancelled: &'a dyn Fn() -> bool,
}

impl Write for SnapshotWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if (self.cancelled)() {
            return Err(io::Error::other("scheduled backup stopped"));
        }
        self.file.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.file.flush()
    }
}
