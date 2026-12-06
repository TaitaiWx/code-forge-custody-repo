use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;

const BACKUP_LOCK: &str = ".forged-backups.lock";
const MIRROR_LOCK: &str = ".forged-backup-mirror.lock";
const MIRROR_WORK_PREFIX: &str = ".forged-mirror-source-";
const SNAPSHOT_WORK_PREFIX: &str = ".forged-snapshot-work-";
const WORK_SUFFIX_LENGTH: usize = 12;

#[derive(Clone)]
pub(crate) struct BackupFile {
    pub name: String,
    pub path: PathBuf,
    pub bytes: i64,
    pub modified: SystemTime,
}

pub(super) struct MirrorSource {
    pub files: Vec<BackupFile>,
    _source: Source,
    _mirror_lock: File,
}

pub(crate) struct BackupDirectory {
    pub root: PathBuf,
    _lock: File,
}

impl BackupDirectory {
    pub(crate) fn try_write(path: &Path) -> Result<Option<Self>> {
        fs::create_dir_all(path).context("prepare backup directory")?;
        let root = path.canonicalize().context("resolve backup volume")?;
        let Some(lock) = try_lock(&root, BACKUP_LOCK, false)? else {
            return Ok(None);
        };
        Ok(Some(Self { root, _lock: lock }))
    }

    pub(super) fn clear_abandoned_work(&self) -> Result<()> {
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            if entry
                .file_name()
                .to_string_lossy()
                .starts_with(SNAPSHOT_WORK_PREFIX)
                && entry.file_type()?.is_dir()
            {
                fs::remove_dir_all(entry.path()).context("clear interrupted backup workspace")?;
            }
        }
        Ok(())
    }

    pub(super) fn work(&self) -> Result<TempDir> {
        private_work(&self.root, SNAPSHOT_WORK_PREFIX)
    }

    pub(crate) fn prune(&self, retain: usize) -> Result<Vec<String>> {
        if retain == 0 {
            return Ok(Vec::new());
        }
        let mut removed = Vec::new();
        for file in archives(&self.root)?.into_iter().skip(retain) {
            fs::remove_file(file.path)
                .with_context(|| format!("remove expired backup {}", file.name))?;
            removed.push(file.name);
        }
        File::open(&self.root)?
            .sync_all()
            .context("sync backup directory")?;
        Ok(removed)
    }

    pub(crate) fn delete(&self, name: &str) -> Result<bool> {
        let Some(file) = inspect_backup(&self.root, name)? else {
            return Ok(false);
        };
        fs::remove_file(file.path).context("remove backup archive")?;
        File::open(&self.root)?
            .sync_all()
            .context("sync backup directory")?;
        Ok(true)
    }
}

enum Source {
    Pinned { _directory: TempDir },
    Locked { _backup_lock: File },
}

pub(super) fn mirror_source(path: &Path) -> Result<Option<MirrorSource>> {
    let root = match path.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("resolve backup volume"),
    };
    let Some(mirror_lock) = try_lock(&root, MIRROR_LOCK, false)? else {
        return Ok(None);
    };
    clear_mirror_work(&root)?;
    let Some(backup_lock) = try_lock(&root, BACKUP_LOCK, true)? else {
        return Ok(None);
    };
    let Some(archive) = latest_archive(&root)? else {
        return Ok(None);
    };
    let mut files = Vec::with_capacity(2);
    let dump_suffix = if archive.name.ends_with(".enc") {
        ".pgdump.enc"
    } else {
        ".pgdump"
    };
    let base = archive.name.strip_suffix(".enc").unwrap_or(&archive.name);
    let dump = format!("{base}{dump_suffix}");
    if let Some(sidecar) = backup_file(&root, dump)? {
        files.push(sidecar);
    }
    files.push(archive);
    let (files, source) = match pin_files(&root, &files) {
        Ok((pinned, directory)) => (
            pinned,
            Source::Pinned {
                _directory: directory,
            },
        ),
        Err(error) => {
            for file in &files {
                verify_source(file, &file.path)?;
            }
            eprintln!("could not pin backup files, keeping the backup volume locked: {error:#}");
            (
                files,
                Source::Locked {
                    _backup_lock: backup_lock,
                },
            )
        }
    };
    Ok(Some(MirrorSource {
        files,
        _mirror_lock: mirror_lock,
        _source: source,
    }))
}

fn try_lock(root: &Path, name: &str, shared: bool) -> Result<Option<File>> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(root.join(name))
        .context("open backup volume lock")?;
    ensure!(file.metadata()?.is_file(), "invalid backup volume lock");
    let result = if shared {
        file.try_lock_shared()
    } else {
        file.try_lock()
    };
    match result {
        Ok(()) => Ok(Some(file)),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(error) => Err(error).context("lock backup volume"),
    }
}

pub(crate) fn latest_archive(root: &Path) -> Result<Option<BackupFile>> {
    Ok(archives(root)?.into_iter().next())
}

pub(crate) fn archives(root: &Path) -> Result<Vec<BackupFile>> {
    let mut archives = Vec::new();
    let listing = match fs::read_dir(root) {
        Ok(listing) => listing,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(archives),
        Err(error) => return Err(error).context("list backup archives"),
    };
    for entry in listing {
        let entry = entry?;
        let Ok(name) = entry.file_name().into_string() else {
            continue;
        };
        if safe_archive_name(&name)
            && let Some(file) = backup_file(root, name)?
        {
            archives.push(file);
        }
    }
    archives.sort_unstable_by(|left, right| {
        (right.modified, &right.name).cmp(&(left.modified, &left.name))
    });
    Ok(archives)
}

pub(crate) fn safe_archive_name(name: &str) -> bool {
    name.starts_with("forged-")
        && (name.ends_with(".tar.gz") || name.ends_with(".tar.gz.enc"))
        && !name.contains(['/', '\\'])
        && !name.chars().any(char::is_control)
        && !name.contains("..")
}

pub(crate) fn inspect_backup(root: &Path, name: &str) -> Result<Option<BackupFile>> {
    ensure!(safe_archive_name(name), "invalid backup name");
    backup_file(root, name.to_owned())
}

pub(crate) fn open_backup(root: &Path, name: &str) -> Result<Option<(File, BackupFile)>> {
    ensure!(safe_archive_name(name), "invalid backup name");
    let path = root.join(name);
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(&path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open backup archive"),
    };
    let info = file.metadata()?;
    if !info.is_file() {
        return Ok(None);
    }
    Ok(Some((
        file,
        BackupFile {
            name: name.to_owned(),
            path,
            bytes: i64::try_from(info.len())?,
            modified: info.modified()?,
        },
    )))
}

fn backup_file(root: &Path, name: String) -> Result<Option<BackupFile>> {
    let path = root.join(&name);
    let metadata = match path.symlink_metadata() {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect backup archive"),
    };
    if !metadata.is_file() {
        return Ok(None);
    }
    Ok(Some(BackupFile {
        name,
        path,
        bytes: i64::try_from(metadata.len()).context("backup size exceeds supported range")?,
        modified: metadata.modified()?,
    }))
}

fn pin_files(root: &Path, files: &[BackupFile]) -> Result<(Vec<BackupFile>, TempDir)> {
    let work = private_work(root, MIRROR_WORK_PREFIX)?;
    let mut pinned = Vec::with_capacity(files.len());
    for file in files {
        let path = work.path().join(&file.name);
        fs::hard_link(&file.path, &path).context("pin backup file for transfer")?;
        verify_source(file, &path)?;
        pinned.push(BackupFile {
            path,
            ..file.clone()
        });
    }
    Ok((pinned, work))
}

fn private_work(root: &Path, prefix: &str) -> Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(prefix).rand_bytes(WORK_SUFFIX_LENGTH);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder
        .tempdir_in(root)
        .context("create private backup workspace")
}

fn verify_source(file: &BackupFile, location: &Path) -> Result<()> {
    let metadata = location
        .symlink_metadata()
        .context("inspect backup source file")?;
    ensure!(
        metadata.is_file()
            && metadata.len() == file.bytes as u64
            && metadata.modified()? == file.modified,
        "backup source changed while preparing files"
    );
    Ok(())
}

fn clear_mirror_work(root: &Path) -> Result<()> {
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        let name = entry.file_name();
        let valid = name
            .to_str()
            .and_then(|name| name.strip_prefix(MIRROR_WORK_PREFIX))
            .is_some_and(|suffix| {
                suffix.len() == WORK_SUFFIX_LENGTH
                    && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
            });
        if valid && entry.file_type()?.is_dir() {
            fs::remove_dir_all(entry.path())
                .context("clear interrupted backup mirror workspace")?;
        }
    }
    Ok(())
}
