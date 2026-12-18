use std::fs::{self, DirBuilder, File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use cap_std::ambient_authority;
use cap_std::fs::{Dir, Permissions, PermissionsExt};
use fs2::FileExt;
use tempfile::{Builder, NamedTempFile};

pub const OWNER_LABEL: &str = "dev.forged.ci.runner";
pub const CLAIM_LABEL: &str = "dev.forged.ci.claim";

pub struct State {
    pub owner: String,
    pub jobs_dir: PathBuf,
    pub sources: crate::source::SourceCache,
    _lock: File,
}

impl State {
    pub fn open(work_dir: &Path, key: &[u8; 32]) -> Result<Self> {
        let uid = unsafe { libc::geteuid() };
        let base = fs::metadata(work_dir)?;
        ensure!(
            base.is_dir()
                && (base.uid() == 0 || base.uid() == uid)
                && (base.mode() & 0o022 == 0 || base.mode() & 0o1000 != 0),
            "runner work directory must be owned by the runner user or root and protected from other users"
        );

        let dir = work_dir.join(format!(".forged-runner-{}", hex::encode(&key[..16])));
        match DirBuilder::new().mode(0o700).create(&dir) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error.into()),
        }
        let state = dir.symlink_metadata()?;
        ensure!(
            state.is_dir() && state.mode() & 0o777 == 0o700 && state.uid() == uid,
            "runner state requires a private directory"
        );
        let lock = OpenOptions::new()
            .read(true)
            .write(true)
            .create(true)
            .truncate(false)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(dir.join("lock"))?;
        ensure!(
            lock.metadata()?.is_file(),
            "runner state lock must be a file"
        );
        FileExt::try_lock_exclusive(&lock).context("lock runner state")?;
        let owner = read_or_create_owner(&dir)?;
        Ok(Self {
            owner,
            jobs_dir: dir.join("jobs"),
            sources: Default::default(),
            _lock: lock,
        })
    }

    pub fn recover_workspaces(&self) -> Result<()> {
        remove_job_directory(&self.jobs_dir)?;
        DirBuilder::new().mode(0o700).create(&self.jobs_dir)?;
        Ok(())
    }

    pub fn job_directory(&self) -> Result<JobDirectory> {
        let path = Builder::new()
            .prefix("forge-job-")
            .tempdir_in(&self.jobs_dir)
            .context("prepare job workspace")?
            .keep();
        Ok(JobDirectory(path))
    }
}

pub struct JobDirectory(pub PathBuf);

impl Drop for JobDirectory {
    fn drop(&mut self) {
        if let Err(error) = remove_job_directory(&self.0) {
            eprintln!("runner workspace cleanup failed: {error:#}");
        }
    }
}

fn read_or_create_owner(dir: &Path) -> Result<String> {
    let path = dir.join("owner");
    match fs::read_to_string(&path) {
        Ok(owner) => {
            ensure!(
                owner.len() == 32 && owner.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid runner state owner"
            );
            Ok(owner)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let owner = crate::random_hex()?;
            let mut file = NamedTempFile::new_in(dir)?;
            file.write_all(owner.as_bytes())?;
            file.as_file().sync_all()?;
            file.persist(path)?;
            Ok(owner)
        }
        Err(error) => Err(error.into()),
    }
}

fn remove_job_directory(path: &Path) -> Result<()> {
    match fs::remove_dir_all(path) {
        Ok(()) => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => {}
        Err(error) => return Err(error.into()),
    }

    // The workspace may have lost directory permissions. Repair traversal
    // inside the workspace without traversing repository symlinks.
    let scope = Dir::open_ambient_dir(
        path.parent().context("workspace has no parent")?,
        ambient_authority(),
    )?;
    let name = Path::new(path.file_name().context("workspace has no name")?);
    repair_directories(&scope, name)?;
    fs::remove_dir_all(path)?;
    Ok(())
}

fn repair_directories(scope: &Dir, path: &Path) -> io::Result<()> {
    if !scope.symlink_metadata(path)?.is_dir() {
        return Ok(());
    }
    scope.set_permissions(path, Permissions::from_mode(0o700))?;
    for entry in scope.read_dir(path)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            repair_directories(scope, &path.join(entry.file_name()))?;
        }
    }
    Ok(())
}
