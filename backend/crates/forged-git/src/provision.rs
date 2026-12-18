use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use tempfile::NamedTempFile;

use crate::{
    ReadRepository, RepositoryLayout, RepositoryPublication, RepositoryPublicationLock,
    active_layout::{REPOSITORY_DIRECTORY, STATE_DIRECTORY, layout_paths},
    layout::{create_private_dir, rename_exclusive},
    nofollow_options,
    publication::{
        PENDING_DIRECTORY, legacy_paths_occupied, publish_id, require_namespace_storage,
        try_lock_repository_publications,
    },
};

const IDENTITY: &str = ".forged-repo-id";
const STAGING_PREFIX: &str = ".forged-preparing-";
pub(crate) const STAGED_REPOSITORY: &str = "repository.git";
const MAX_INSPECTED_ENTRIES: usize = 64;
const MAX_INSPECTED_BYTES: usize = 128 * 1024;

#[derive(Debug)]
pub enum RepositoryProvisionError {
    ExistingDirectory,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for RepositoryProvisionError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

/// An unpublished Git directory on the destination volume.
pub struct StagedRepository {
    root: PathBuf,
    layout: RepositoryLayout,
    parent: PathBuf,
    destination: PathBuf,
    wiki: PathBuf,
    path: PathBuf,
    temporary: tempfile::TempDir,
}

impl StagedRepository {
    pub async fn prepare(
        root: &Path,
        namespace: &str,
        name: &str,
        layout: RepositoryLayout,
    ) -> Result<Self> {
        let (root, namespace, name) = (root.to_owned(), namespace.to_owned(), name.to_owned());
        tokio::task::spawn_blocking(move || prepare_location(&root, &namespace, &name, layout))
            .await
            .context("prepare repository staging")?
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// Validate and sync Git data before acquiring database write locks.
    pub async fn finish(self) -> Result<PreparedRepository> {
        tokio::task::spawn_blocking(move || {
            validate_clone(&self.path)?;
            let bytes = sync_cloned_directory(&self.path)?;
            Ok(PreparedRepository {
                staged: self,
                bytes,
            })
        })
        .await
        .context("prepare cloned repository for publication")?
    }
}

pub struct PreparedRepository {
    staged: StagedRepository,
    bytes: i64,
}

impl PreparedRepository {
    pub fn size_bytes(&self, id: i64) -> Result<i64> {
        ensure!(id > 0, "invalid repository ID");
        self.bytes
            .checked_add(i64::from(id.ilog10()) + 2)
            .context("repository storage size is too large")
    }

    pub fn try_lock_publication(&self) -> Result<Option<RepositoryPublicationLock>> {
        try_lock_repository_publications(&self.staged.root)
    }

    pub async fn publish(
        self,
        id: i64,
        lock: RepositoryPublicationLock,
    ) -> Result<RepositoryPublication, RepositoryProvisionError> {
        tokio::task::spawn_blocking(move || publish(self.staged, id, None, lock))
            .await
            .context("publish cloned repository")?
    }
}

/// Copy the advertised branches and tags into independent Git object storage.
pub async fn stage_repository_fork(
    source: &ReadRepository,
    root: &Path,
    namespace: &str,
    name: &str,
    default_branch: &str,
    layout: RepositoryLayout,
) -> Result<PreparedRepository, RepositoryProvisionError> {
    let staged = StagedRepository::prepare(root, namespace, name, layout).await?;
    if legacy_paths_occupied(&staged.root, &staged.destination, &staged.wiki)? {
        return Err(RepositoryProvisionError::ExistingDirectory);
    }
    let mut command = provision_command(staged.temporary.path());
    command
        .env("GIT_ALLOW_PROTOCOL", "file")
        .args([
            "-c",
            "transfer.hideRefs=refs/forged/",
            "-c",
            "transfer.hideRefs=refs/forks/",
            "clone",
            "--bare",
            "--no-local",
            "--no-recurse-submodules",
            "--template=",
            "--quiet",
            "--",
        ])
        .arg(&source.path)
        .arg(&staged.path);
    run_provision_git(command, Duration::from_secs(15 * 60), "clone fork").await?;

    let mut command = provision_command(staged.temporary.path());
    command
        .arg("--git-dir")
        .arg(&staged.path)
        .args(["symbolic-ref", "HEAD"])
        .arg(format!("refs/heads/{default_branch}"));
    run_provision_git(command, Duration::from_secs(10), "set fork default branch").await?;
    Ok(staged.finish().await?)
}

/// Publish an empty bare repository before its database transaction commits.
/// A previous attempt may only be reused if it has a Forge identity and its
/// tree matches an untouched new initialization, including every object path.
pub async fn provision_repository(
    root: PathBuf,
    namespace: String,
    name: String,
    id: i64,
    layout: RepositoryLayout,
) -> Result<RepositoryPublication, RepositoryProvisionError> {
    let staged = StagedRepository::prepare(&root, &namespace, &name, layout).await?;
    let mut command = provision_command(staged.temporary.path());
    command
        .args([
            "init",
            "--bare",
            "--initial-branch=main",
            "--object-format=sha1",
            "--template=",
            "--",
        ])
        .arg(&staged.path);
    run_provision_git(
        command,
        Duration::from_secs(10),
        "initialize bare Git repository",
    )
    .await?;
    tokio::task::spawn_blocking(move || {
        let expected = virgin_digest(&staged.path, true)?;
        let lock = try_lock_repository_publications(&staged.root)?
            .context("repository backup is in progress; retry publication")?;
        publish(staged, id, Some(expected), lock)
    })
    .await
    .context("publish repository directory")?
}

fn provision_command(cwd: &Path) -> tokio::process::Command {
    let mut command = tokio::process::Command::new(crate::git_executable());
    command
        .env_clear()
        .env("LC_ALL", "C")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .current_dir(cwd)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    #[cfg(unix)]
    command.process_group(0);
    command
}

async fn run_provision_git(
    mut command: tokio::process::Command,
    timeout: Duration,
    action: &'static str,
) -> Result<()> {
    let mut child = command
        .spawn()
        .with_context(|| format!("start Git to {action}"))?;
    let status = match tokio::time::timeout(timeout, child.wait()).await {
        Ok(status) => status.with_context(|| format!("wait for Git to {action}"))?,
        Err(_) => {
            #[cfg(unix)]
            if let Some(id) = child.id() {
                // Clone can leave an upload-pack or index-pack subprocess.
                unsafe { libc::kill(-(id as libc::pid_t), libc::SIGKILL) };
            }
            let _ = child.kill().await;
            anyhow::bail!("Git timed out attempting to {action}");
        }
    };
    ensure!(status.success(), "Git failed to {action}");
    Ok(())
}

fn prepare_location(
    root: &Path,
    namespace: &str,
    name: &str,
    layout: RepositoryLayout,
) -> Result<StagedRepository> {
    let root = root.canonicalize().context("resolve repository root")?;
    let paths = layout_paths(&root);
    let destination = paths.legacy_path(namespace, name)?;
    let wiki = paths.legacy_path(namespace, &format!("{name}.wiki"))?;
    let parent = match layout {
        RepositoryLayout::Slug => destination
            .parent()
            .context("repository has no parent directory")?
            .to_owned(),
        RepositoryLayout::Id => {
            ensure!(
                ![REPOSITORY_DIRECTORY, STATE_DIRECTORY, PENDING_DIRECTORY]
                    .iter()
                    .any(|directory| destination.starts_with(root.join(*directory))),
                "repository slug overlaps a reserved storage directory"
            );
            root.join(REPOSITORY_DIRECTORY)
        }
    };
    let mut path = root.clone();
    for component in parent.strip_prefix(&root)?.components() {
        let child = path.join(component);
        create_private_dir(&child)?;
        File::open(&path)?.sync_all()?;
        path = child;
    }
    let temporary = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(&parent)?;
    let path = temporary.path().join(STAGED_REPOSITORY);
    Ok(StagedRepository {
        root,
        layout,
        parent,
        destination,
        wiki,
        path,
        temporary,
    })
}

fn validate_clone(path: &Path) -> Result<()> {
    let regular_directory =
        |path: &Path| fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir());
    ensure!(
        regular_directory(path)
            && regular_directory(&path.join("objects"))
            && fs::symlink_metadata(path.join("HEAD")).is_ok_and(|meta| meta.is_file()),
        "staged Git repository has an invalid layout"
    );
    for name in ["objects/info/alternates", "objects/info/http-alternates"] {
        ensure!(
            path_absent(&path.join(name))?,
            "staged Git repository has alternates"
        );
    }
    Ok(())
}

fn sync_cloned_directory(path: &Path) -> Result<i64> {
    let mut total = 0i64;
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let kind = entry.file_type()?;
        let bytes = if kind.is_dir() {
            sync_cloned_directory(&entry.path())?
        } else if kind.is_file() {
            let file = open_regular(&entry.path())?;
            let metadata = file.metadata()?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                ensure!(metadata.nlink() == 1, "staged Git file has hard links");
            }
            file.sync_all()?;
            i64::try_from(metadata.len())?
        } else {
            anyhow::bail!("unexpected entry in cloned Git repository");
        };
        total = total
            .checked_add(bytes)
            .context("repository storage size is too large")?;
    }
    File::open(path)?.sync_all()?;
    Ok(total)
}

fn path_absent(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(true),
        Err(error) => Err(error).context("inspect repository publication path"),
    }
}

fn publish(
    staged: StagedRepository,
    id: i64,
    empty_digest: Option<[u8; 32]>,
    snapshot: RepositoryPublicationLock,
) -> Result<RepositoryPublication, RepositoryProvisionError> {
    if staged.layout == RepositoryLayout::Id {
        return publish_id(
            &staged.root,
            id,
            &staged.destination,
            &staged.wiki,
            &staged.path,
            snapshot,
        );
    }
    require_namespace_storage(&staged.root, id)?;
    if !path_absent(&staged.wiki)? {
        return Err(RepositoryProvisionError::ExistingDirectory);
    }
    stamp_repository_identity(&staged.path, id)?;
    match rename_exclusive(&staged.path, &staged.destination) {
        Ok(()) => (),
        Err(error)
            if error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::AlreadyExists) =>
        {
            if !empty_digest.is_some_and(|digest| can_reuse(&staged.destination, digest, id)) {
                return Err(RepositoryProvisionError::ExistingDirectory);
            }
            File::open(&staged.destination)
                .and_then(|dir| dir.sync_all())
                .context("sync recovered empty repository")?;
        }
        Err(error) => return Err(error.into()),
    }
    File::open(&staged.parent)
        .and_then(|dir| dir.sync_all())
        .context("sync repository publication")?;
    Ok(RepositoryPublication::slug(snapshot))
}

fn can_reuse(destination: &Path, expected: [u8; 32], id: i64) -> bool {
    fs::symlink_metadata(destination).is_ok_and(|metadata| metadata.is_dir())
        && read_identity(destination).is_ok_and(|value| value == Some(id))
        && virgin_digest(destination, false).is_ok_and(|digest| digest == expected)
}

fn virgin_digest(path: &Path, sync: bool) -> Result<[u8; 32]> {
    let mut digest = Sha256::new();
    let mut remaining = MAX_INSPECTED_ENTRIES;
    let mut bytes = MAX_INSPECTED_BYTES;
    hash_directory(path, 0, &mut remaining, &mut bytes, &mut digest, sync)?;
    Ok(digest.finalize().into())
}

fn hash_directory(
    path: &Path,
    depth: usize,
    remaining: &mut usize,
    bytes: &mut usize,
    digest: &mut Sha256,
    sync: bool,
) -> Result<()> {
    ensure!(
        depth < 5,
        "unexpected directory depth in empty Git repository"
    );
    let mut entries = fs::read_dir(path)?
        .take(*remaining + 1)
        .collect::<io::Result<Vec<_>>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let name = entry.file_name();
        if depth == 0 && name == IDENTITY {
            continue;
        }
        ensure!(*remaining > 0, "unexpected files in empty Git repository");
        *remaining -= 1;
        let kind = entry.file_type()?;
        let path = entry.path();
        digest.update(name.as_encoded_bytes());
        digest.update([0]);
        if kind.is_dir() {
            digest.update(b"d");
            hash_directory(&path, depth + 1, remaining, bytes, digest, sync)?;
            digest.update(b"]");
        } else if kind.is_file() {
            digest.update(b"f");
            let file = open_regular(&path)?;
            let mut contents = Vec::new();
            (&file).take(*bytes as u64 + 1).read_to_end(&mut contents)?;
            ensure!(
                contents.len() <= *bytes,
                "unexpected file size in empty Git repository"
            );
            *bytes -= contents.len();
            digest.update((contents.len() as u64).to_be_bytes());
            digest.update(&contents);
            if sync {
                file.sync_all()?;
            }
        } else {
            anyhow::bail!("unexpected entry in empty Git repository");
        }
    }
    if sync {
        File::open(path)?.sync_all()?;
    }
    Ok(())
}

pub(crate) fn stamp_repository_identity(path: &Path, id: i64) -> Result<()> {
    ensure!(id > 0, "invalid repository ID");
    match read_identity(path)? {
        Some(existing) => ensure!(existing == id, "repository identity belongs to another row"),
        None => {
            let mut file = NamedTempFile::new_in(path)?;
            writeln!(file, "{id}")?;
            file.as_file().sync_all()?;
            if let Err(error) = file.persist_noclobber(path.join(IDENTITY)) {
                if error.error.kind() != io::ErrorKind::AlreadyExists {
                    return Err(error.error).context("publish repository identity");
                }
                ensure!(
                    read_identity(path)? == Some(id),
                    "repository identity belongs to another row"
                );
            }
        }
    }
    File::open(path)?
        .sync_all()
        .context("sync repository identity directory")?;
    Ok(())
}

pub(crate) fn read_identity(path: &Path) -> Result<Option<i64>> {
    let file = match open_regular(&path.join(IDENTITY)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open repository identity"),
    };
    let mut value = String::new();
    file.take(32).read_to_string(&mut value)?;
    ensure!(value.len() < 32, "invalid repository identity");
    let id = value
        .trim()
        .parse::<i64>()
        .context("decode repository identity")?;
    ensure!(id > 0, "invalid repository identity");
    Ok(Some(id))
}

fn open_regular(path: &Path) -> io::Result<File> {
    let mut options = nofollow_options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.read(true).open(path)?;
    if !file.metadata()?.is_file() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "expected regular repository file",
        ));
    }
    Ok(file)
}

/// Enforce the catalog ID when present. Older directories have no marker.
pub fn verify_repository_identity(path: &Path, id: i64) -> Result<()> {
    if let Some(published) = read_identity(path)? {
        ensure!(
            published == id,
            "repository identity does not match its catalog entry"
        );
    }
    Ok(())
}
