use std::{
    collections::HashSet,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Seek, Write},
    path::{Component, Path, PathBuf},
    thread,
};

use anyhow::{Context, Result, anyhow, ensure};
use cap_std::{
    ambient_authority,
    fs::{Dir, DirBuilder, OpenOptions},
};
use flate2::{Compression, read::MultiGzDecoder, write::GzEncoder};
use tar::{Archive, Builder, EntryType, Header};
use tempfile::NamedTempFile;

use crate::{
    POSTGRES_DUMP_ENTRY, archive_reader, encrypt_stream, postgres::verify_snapshot,
    write_postgres_dump,
};

#[cfg(unix)]
use cap_std::fs::{DirBuilderExt, OpenOptionsExt, Permissions, PermissionsExt};

#[derive(Clone, Copy)]
pub enum DataArchiveDatabase<'a> {
    /// Copy the SQLite database and its sidecars. Stop writers first.
    Sqlite,
    Postgres {
        dump_dsn: Option<&'a str>,
    },
}

pub struct BackupPaths {
    pub archive: PathBuf,
    pub postgres_dump: Option<PathBuf>,
}

/// Write a Forge tar.gz backup and optionally a PostgreSQL custom dump
/// sidecar. Stop writers before creating a filesystem or paired snapshot.
pub fn backup_data_directory(
    data_dir: &Path,
    output: &Path,
    database: DataArchiveDatabase<'_>,
    passphrase: &[u8],
) -> Result<BackupPaths> {
    let root = data_dir
        .canonicalize()
        .with_context(|| format!("open {}", data_dir.display()))?;
    ensure!(
        root.is_dir(),
        "data dir {} is not a directory",
        data_dir.display()
    );
    let encrypted = !passphrase.is_empty();
    let archive_base = if encrypted && output.extension() == Some(OsStr::new("enc")) {
        output.with_extension("")
    } else {
        output.to_path_buf()
    };
    let archive_path = if encrypted {
        append_suffix(&archive_base, ".enc")
    } else {
        archive_base.clone()
    };
    let dump_path = append_suffix(
        &archive_base,
        if encrypted { ".pgdump.enc" } else { ".pgdump" },
    );
    let mut pending_archive = stage_file(&archive_path, ".forged-backup-")?;
    let mut excluded = HashSet::new();
    for path in [
        root.join("backups"),
        archive_path.clone(),
        dump_path.clone(),
        pending_archive.path().to_owned(),
    ] {
        exclude_path(&mut excluded, &path)?;
    }
    ensure!(
        !excluded.contains(&root),
        "cannot exclude the entire data directory from a backup"
    );
    let omit_sqlite = matches!(database, DataArchiveDatabase::Postgres { .. });
    write_archive(
        pending_archive.as_file_mut(),
        &root,
        &excluded,
        omit_sqlite,
        None,
        passphrase,
    )?;
    pending_archive
        .as_file()
        .sync_all()
        .context("sync data archive")?;

    let postgres_dump = if let DataArchiveDatabase::Postgres {
        dump_dsn: Some(dsn),
    } = database
    {
        let mut pending_dump = stage_file(&dump_path, ".forged-pgdump-")?;
        write_postgres_dump(dsn, &mut pending_dump, passphrase)?;
        pending_dump
            .as_file()
            .sync_all()
            .context("sync PostgreSQL dump")?;
        publish_file(pending_dump, &dump_path)?;
        Some(dump_path)
    } else {
        None
    };
    publish_file(pending_archive, &archive_path)?;
    Ok(BackupPaths {
        archive: archive_path,
        postgres_dump,
    })
}

fn append_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut value = OsString::from(path);
    value.push(suffix);
    value.into()
}

pub(crate) fn stage_file(output: &Path, prefix: &str) -> Result<NamedTempFile> {
    ensure!(
        !output
            .symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir()),
        "backup output {} is a directory",
        output.display()
    );
    let dir = output_directory(output);
    tempfile::Builder::new()
        .prefix(prefix)
        .tempfile_in(dir)
        .with_context(|| format!("stage backup in {}", dir.display()))
}

pub(crate) fn publish_file(file: NamedTempFile, output: &Path) -> Result<()> {
    file.persist(output)
        .map_err(|error| error.error)
        .with_context(|| format!("publish backup to {}", output.display()))?;
    let directory = output_directory(output);
    File::open(directory)
        .and_then(|directory| directory.sync_all())
        .with_context(|| format!("sync backup directory {}", directory.display()))
}

fn output_directory(output: &Path) -> &Path {
    output
        .parent()
        .filter(|directory| !directory.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

pub(crate) fn exclude_path(excluded: &mut HashSet<PathBuf>, path: &Path) -> Result<()> {
    let absolute = std::path::absolute(path)?;
    let resolved = match absolute.canonicalize() {
        Ok(resolved) => Some(resolved),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            match (absolute.parent(), absolute.file_name()) {
                (Some(parent), Some(name)) => {
                    parent.canonicalize().ok().map(|parent| parent.join(name))
                }
                _ => None,
            }
        }
        Err(error) => return Err(error).with_context(|| format!("exclude {}", path.display())),
    };
    excluded.insert(absolute);
    if let Some(resolved) = resolved {
        excluded.insert(resolved);
    }
    Ok(())
}

pub(crate) struct DatabaseEntry {
    pub(crate) name: &'static str,
    pub(crate) size: u64,
    pub(crate) reader: Box<dyn Read + Send>,
}

pub(crate) fn write_archive(
    output: impl Write,
    root: &Path,
    excluded: &HashSet<PathBuf>,
    omit_sqlite: bool,
    database: Option<DatabaseEntry>,
    passphrase: &[u8],
) -> Result<()> {
    if passphrase.is_empty() {
        return write_data_tar(output, root, excluded, omit_sqlite, database);
    }
    thread::scope(|scope| -> Result<()> {
        let (input, pipe) = io::pipe()?;
        let producer =
            scope.spawn(move || write_data_tar(pipe, root, excluded, omit_sqlite, database));
        let written = encrypt_stream(output, input, passphrase);
        let produced = producer
            .join()
            .map_err(|_| anyhow!("backup archive producer failed"))?;
        written?;
        produced
    })
}

fn write_data_tar(
    output: impl Write,
    root: &Path,
    excluded: &HashSet<PathBuf>,
    omit_sqlite: bool,
    database: Option<DatabaseEntry>,
) -> Result<()> {
    let gzip = GzEncoder::new(output, Compression::default());
    let mut tar = Builder::new(gzip);
    if let Some(mut entry) = database {
        let mut header = Header::new_gnu();
        header.set_entry_type(EntryType::Regular);
        header.set_mode(0o600);
        header.set_size(entry.size);
        let mut bounded = (&mut entry.reader).take(entry.size);
        tar.append_data(&mut header, entry.name, &mut bounded)?;
        ensure!(bounded.limit() == 0, "database snapshot was truncated");
        ensure!(
            entry.reader.read(&mut [0])? == 0,
            "database snapshot exceeded its recorded size"
        );
    }
    let tree = ArchiveTree {
        root,
        excluded,
        omit_sqlite,
    };
    tree.append_children(&mut tar, root, Path::new(""))?;
    tar.into_inner()?.finish()?;
    Ok(())
}

struct ArchiveTree<'a> {
    root: &'a Path,
    excluded: &'a HashSet<PathBuf>,
    omit_sqlite: bool,
}

impl ArchiveTree<'_> {
    fn append_children(
        &self,
        tar: &mut Builder<impl Write>,
        source: &Path,
        prefix: &Path,
    ) -> Result<()> {
        let mut children = fs::read_dir(source)?.collect::<io::Result<Vec<_>>>()?;
        children.sort_unstable_by_key(fs::DirEntry::file_name);
        for child in children {
            let source = child.path();
            let name = prefix.join(child.file_name());
            self.append(tar, &source, &name)
                .with_context(|| format!("archive {}", source.display()))?;
        }
        Ok(())
    }

    fn append(&self, tar: &mut Builder<impl Write>, source: &Path, name: &Path) -> Result<()> {
        if self.excluded.contains(source) || omit(name, self.omit_sqlite) {
            return Ok(());
        }
        ensure!(
            name != Path::new(POSTGRES_DUMP_ENTRY),
            "data directory contains reserved backup entry"
        );
        let metadata = source.symlink_metadata()?;
        if metadata.is_dir() {
            tar.append_dir(name, source)?;
            return self.append_children(tar, source, name);
        }
        if metadata.is_file() {
            return append_file(tar, source, name);
        }
        if metadata.is_symlink() && managed_directory(name) {
            let resolved = source.canonicalize()?;
            ensure!(
                resolved.is_dir() && !self.root.starts_with(&resolved),
                "invalid shared directory for {}: {}",
                name.display(),
                resolved.display()
            );
            return self.append(tar, &resolved, name);
        }
        if metadata.is_symlink()
            && [".internal_token", "ssh_host_ed25519"]
                .iter()
                .any(|key| name == Path::new(key))
        {
            return append_file(tar, source, name);
        }
        Ok(())
    }
}

fn omit(name: &Path, omit_sqlite: bool) -> bool {
    [
        "ci-cache",
        "registry/uploads",
        "registry/.blob-gc.lock",
        "registry/.maintenance.lock",
    ]
    .iter()
    .any(|entry| name == Path::new(entry))
        || transient_repository_staging(name)
        || omit_sqlite
            && [
                "forged.db",
                "forged.db-wal",
                "forged.db-shm",
                "forged.db-journal",
            ]
            .iter()
            .any(|entry| name == Path::new(entry))
}

fn transient_repository_staging(name: &Path) -> bool {
    // A clone or receive process can change these directories during a
    // backup. Publication directories and recovery journals are durable.
    if !name.starts_with("repos")
        || name
            .ancestors()
            .skip(1)
            .any(|parent| parent.extension() == Some(OsStr::new("git")))
    {
        return false;
    }
    let Some(component) = name.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    let suffix = component.strip_prefix(".forged-preparing-").or_else(|| {
        if name.parent() == Some(Path::new("repos")) {
            component.strip_prefix(".forged-receive-")
        } else {
            None
        }
    });
    suffix.is_some_and(|suffix| {
        (1..=32).contains(&suffix.len()) && suffix.bytes().all(|ch| ch.is_ascii_alphanumeric())
    })
}

fn managed_directory(name: &Path) -> bool {
    ["repos", "registry", "lfs", "artifacts", "release-assets"]
        .iter()
        .any(|entry| name == Path::new(entry))
}

fn append_file(tar: &mut Builder<impl Write>, source: &Path, name: &Path) -> Result<()> {
    ensure!(
        source.metadata()?.is_file(),
        "backup input is not a regular file"
    );
    let mut file = File::open(source)?;
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "backup input is not a regular file");
    let mut header = Header::new_gnu();
    header.set_metadata(&metadata);
    let mut bounded = (&mut file).take(metadata.len());
    tar.append_data(&mut header, name, &mut bounded)?;
    ensure!(
        bounded.limit() == 0 && file.metadata()?.len() == metadata.len(),
        "file changed during backup"
    );
    Ok(())
}

/// Verify the entire backup and then restore regular files and directories
/// beneath the selected data directory. The embedded PostgreSQL dump is
/// reserved for the separate database restore command.
pub fn restore_data_directory(
    input: &Path,
    data_dir: &Path,
    passphrase: &[u8],
    force: bool,
) -> Result<()> {
    let mut file = File::open(input).with_context(|| format!("open {}", input.display()))?;
    let (payload, _) = archive_reader(&mut file, passphrase)?;
    verify_snapshot(payload).context("verify backup before restore")?;
    file.rewind()?;

    fs::create_dir_all(data_dir).with_context(|| format!("create {}", data_dir.display()))?;
    let destination = Dir::open_ambient_dir(data_dir, ambient_authority())
        .with_context(|| format!("open {}", data_dir.display()))?;
    ensure!(
        force || destination.entries()?.next().transpose()?.is_none(),
        "data dir {} is not empty; pass --force to overwrite",
        data_dir.display()
    );

    let (payload, _) = archive_reader(file, passphrase)?;
    let mut archive = Archive::new(MultiGzDecoder::new(payload));
    for entry in archive.entries()? {
        let mut entry = entry?;
        let Some(name) = local_archive_path(&entry.path()?) else {
            continue;
        };
        if name == Path::new(POSTGRES_DUMP_ENTRY) {
            continue;
        }
        let kind = entry.header().entry_type();
        if kind == EntryType::Directory {
            let mut builder = DirBuilder::new();
            builder.recursive(true);
            #[cfg(unix)]
            builder.mode((entry.header().mode()? & 0o777) | 0o700);
            destination
                .create_dir_with(&name, &builder)
                .with_context(|| format!("restore directory {}", name.display()))?;
        } else if kind.is_file() {
            restore_file(&destination, &name, &mut entry, force)
                .with_context(|| format!("restore file {}", name.display()))?;
        }
    }
    let mut gzip = archive.into_inner();
    io::copy(&mut gzip, &mut io::sink())?;
    io::copy(&mut gzip.into_inner(), &mut io::sink())?;
    Ok(())
}

fn local_archive_path(path: &Path) -> Option<PathBuf> {
    let mut relative = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Normal(name) => relative.push(name),
            Component::CurDir => {}
            Component::ParentDir if relative.pop() => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    (!relative.as_os_str().is_empty()).then_some(relative)
}

fn restore_file<R: Read>(
    destination: &Dir,
    name: &Path,
    entry: &mut tar::Entry<'_, R>,
    force: bool,
) -> Result<()> {
    let parent = name
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    destination.create_dir_all(parent)?;
    let parent = destination.open_dir(parent)?;
    let basename = name.file_name().context("invalid file name in archive")?;

    let mut random = [0u8; 16];
    getrandom::fill(&mut random).map_err(|error| anyhow!("backup random bytes: {error}"))?;
    let pending = format!(".forged-restore-{}", hex::encode(random));
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    options.mode(0o600);
    let mut file = parent.open_with(&pending, &options)?;
    let result = (|| -> Result<()> {
        let expected = entry.size();
        ensure!(
            io::copy(entry, &mut file)? == expected,
            "truncated backup entry"
        );
        #[cfg(unix)]
        file.set_permissions(Permissions::from_mode(entry.header().mode()? & 0o777))?;
        file.sync_all()?;
        drop(file);
        if force {
            parent.rename(&pending, &parent, basename)?;
        } else {
            parent.hard_link(&pending, &parent, basename)?;
            parent.remove_file(&pending)?;
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = parent.remove_file(&pending);
    }
    result
}
