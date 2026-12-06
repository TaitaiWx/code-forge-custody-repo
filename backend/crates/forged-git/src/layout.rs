use crate::git;
use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io;
use std::path::{Component, Path, PathBuf};

pub struct Layout {
    legacy_root: PathBuf,
    id_root: PathBuf,
}

#[derive(Serialize)]
pub struct LayoutReport {
    pub repository_id: i64,
    pub legacy_path: PathBuf,
    pub id_path: PathBuf,
    pub legacy: Option<RepoSnapshot>,
    pub candidate: Option<RepoSnapshot>,
    pub state: CopyState,
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
pub enum CopyState {
    Missing,
    LegacyOnly,
    IdOnly,
    Diverged,
    MatchingRefs,
    MatchingAndVerified,
}

#[derive(Serialize)]
pub struct RepoSnapshot {
    pub object_format: String,
    pub ref_count: usize,
    pub ref_digest: String,
    pub objects_verified: bool,
}

impl Layout {
    pub fn new(legacy_root: PathBuf, id_root: PathBuf) -> Self {
        Self {
            legacy_root,
            id_root,
        }
    }

    pub fn legacy_path(&self, namespace: &str, name: &str) -> Result<PathBuf> {
        ensure!(
            namespace.split('/').all(safe_component) && safe_component(name),
            "invalid repository namespace or name"
        );
        Ok(self.legacy_root.join(namespace).join(format!("{name}.git")))
    }

    pub fn id_path(&self, id: i64) -> Result<PathBuf> {
        ensure!(id > 0, "invalid repository ID");
        Ok(self
            .id_root
            .join(format!("{:02x}", id % 256))
            .join(format!("{id}.git")))
    }

    pub fn compare(
        &self,
        id: i64,
        namespace: &str,
        name: &str,
        verify_objects: bool,
    ) -> Result<LayoutReport> {
        let legacy_path = self.legacy_path(namespace, name)?;
        let id_path = self.id_path(id)?;
        let legacy_directory = existing_directory(&self.legacy_root, &legacy_path)?;
        let candidate_directory = existing_directory(&self.id_root, &id_path)?;
        if let (Some(legacy), Some(candidate)) = (&legacy_directory, &candidate_directory) {
            ensure!(
                legacy != candidate,
                "legacy and ID layout refer to the same directory"
            );
        }
        let legacy = legacy_directory
            .map(|path| snapshot(&path, verify_objects))
            .transpose()
            .context("inspect legacy repository")?;
        let candidate = candidate_directory
            .map(|path| snapshot(&path, verify_objects))
            .transpose()
            .context("inspect repository in ID layout")?;
        let state = match (&legacy, &candidate) {
            (None, None) => CopyState::Missing,
            (Some(_), None) => CopyState::LegacyOnly,
            (None, Some(_)) => CopyState::IdOnly,
            (Some(left), Some(right)) if left.ref_digest != right.ref_digest => CopyState::Diverged,
            (Some(left), Some(right)) if left.objects_verified && right.objects_verified => {
                CopyState::MatchingAndVerified
            }
            _ => CopyState::MatchingRefs,
        };
        Ok(LayoutReport {
            repository_id: id,
            legacy_path,
            id_path,
            legacy,
            candidate,
            state,
        })
    }

    /// Take an offline copy. Its path becomes visible only after full
    /// verification, and the source remains the active repository.
    pub fn stage(&self, id: i64, namespace: &str, name: &str) -> Result<LayoutReport> {
        let legacy_path = self.legacy_path(namespace, name)?;
        let id_path = self.id_path(id)?;
        let source = existing_directory(&self.legacy_root, &legacy_path)?
            .with_context(|| format!("missing repository: {}", legacy_path.display()))?;
        let previous = snapshot(&source, false)?;
        let shard = id_path.parent().context("ID path has no shard directory")?;
        let legacy_root = self.legacy_root.canonicalize()?;
        let root = absolute_destination(&self.id_root)?;
        ensure!(
            !root.starts_with(&legacy_root) && !legacy_root.starts_with(&root),
            "ID root must be separate from the legacy repository root"
        );
        create_private_dir(&self.id_root)?;
        create_private_dir(shard)?;
        let destination = shard
            .canonicalize()?
            .join(id_path.file_name().context("ID path has no filename")?);
        ensure!(
            !destination.try_exists()?,
            "candidate repository already exists: {}",
            id_path.display()
        );
        let temporary = tempfile::Builder::new()
            .prefix(".staging-")
            .tempdir_in(shard)?;
        let staged = temporary.path().join("repository.git");
        create_private_dir(&staged)?;
        copy_directory(&source, &staged)?;
        let candidate = snapshot(&staged, true)?;
        let legacy = snapshot(&source, true)?;
        ensure!(
            previous.ref_digest == candidate.ref_digest
                && candidate.ref_digest == legacy.ref_digest,
            "Git references changed during the offline copy"
        );
        rename_exclusive(&staged, &destination)?;
        File::open(shard)?.sync_all()?;
        File::open(&self.id_root)?.sync_all()?;
        Ok(LayoutReport {
            repository_id: id,
            legacy_path,
            id_path,
            legacy: Some(legacy),
            candidate: Some(candidate),
            state: CopyState::MatchingAndVerified,
        })
    }
}

fn absolute_destination(path: &Path) -> Result<PathBuf> {
    // The output parent must resolve before checking whether it overlaps
    // the source tree. The output root itself can be new.
    match path.canonicalize() {
        Ok(resolved) => Ok(resolved),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let parent = path
                .parent()
                .filter(|path| !path.as_os_str().is_empty())
                .unwrap_or_else(|| Path::new("."))
                .canonicalize()
                .context("ID root parent must be an existing directory")?;
            Ok(parent.join(path.file_name().context("invalid ID root")?))
        }
        Err(error) => Err(error).context("resolve ID root"),
    }
}

pub(crate) fn create_private_dir(path: &Path) -> Result<()> {
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    match builder.create(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            ensure!(
                fs::symlink_metadata(path)?.is_dir(),
                "unexpected directory type: {}",
                path.display()
            );
            Ok(())
        }
        Err(error) => Err(error).with_context(|| format!("create {}", path.display())),
    }
}

fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    for entry in fs::read_dir(source)? {
        let entry = entry?;
        let name = entry.file_name();
        let from = entry.path();
        let to = destination.join(&name);
        ensure!(
            !name.as_encoded_bytes().ends_with(b".lock"),
            "lock file present: {}",
            from.display()
        );
        let kind = entry.file_type()?;
        if kind.is_dir() {
            create_private_dir(&to)?;
            copy_directory(&from, &to)?;
        } else if kind.is_file() {
            fs::copy(&from, &to).with_context(|| format!("copy {}", from.display()))?;
            File::open(to)?.sync_all()?;
        } else {
            bail!("cannot stage special file: {}", from.display());
        }
    }
    File::open(destination)?.sync_all()?;
    Ok(())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub fn rename_exclusive(source: &Path, destination: &Path) -> Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let from = CString::new(source.as_os_str().as_bytes())?;
    let to = CString::new(destination.as_os_str().as_bytes())?;
    // These calls read two NUL-terminated paths and atomically fail when
    // the destination already exists, including when another copy wins.
    #[cfg(target_os = "linux")]
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            from.as_ptr(),
            libc::AT_FDCWD,
            to.as_ptr(),
            libc::RENAME_NOREPLACE,
        )
    };
    #[cfg(target_os = "macos")]
    let result = unsafe { libc::renamex_np(from.as_ptr(), to.as_ptr(), libc::RENAME_EXCL) };
    if result != 0 {
        return Err(io::Error::last_os_error())
            .with_context(|| format!("publish candidate at {}", destination.display()));
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
pub fn rename_exclusive(_source: &Path, _destination: &Path) -> Result<()> {
    bail!("atomic copy publication requires Linux or macOS")
}

fn safe_component(value: &str) -> bool {
    !value.is_empty()
        && !value.contains(['\\', '\0'])
        && !value.chars().any(char::is_control)
        && matches!(Path::new(value).components().next(), Some(Component::Normal(part)) if part == value)
}

fn existing_directory(root: &Path, path: &Path) -> Result<Option<PathBuf>> {
    let mut current = match root.canonicalize() {
        Ok(root) => root,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).with_context(|| format!("resolve {}", root.display())),
    };
    for component in path.strip_prefix(root)?.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.is_dir() => {}
            Ok(_) => bail!("not a real repository directory: {}", current.display()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err(error).with_context(|| format!("inspect {}", current.display()));
            }
        }
    }
    Ok(Some(current))
}

pub(crate) fn snapshot(path: &Path, verify_objects: bool) -> Result<RepoSnapshot> {
    for dependency in ["commondir", "objects/info/alternates"] {
        match fs::symlink_metadata(path.join(dependency)) {
            Ok(_) => bail!(
                "repository depends on a separate object store: {}",
                path.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("check repository object storage"),
        }
    }
    ensure!(
        git_output(path, &["rev-parse", "--is-bare-repository"])? == b"true\n",
        "{} is not a bare Git repository",
        path.display()
    );
    if verify_objects {
        ensure_complete_object_store(path)?;
    }
    let object_format =
        String::from_utf8(git_output(path, &["rev-parse", "--show-object-format"])?)?;
    let (ref_digest, ref_count) = ref_digest(path, object_format.trim())?;
    if verify_objects {
        git_output(path, &["fsck", "--full", "--no-dangling", "--no-progress"])?;
        let (after, _) = self::ref_digest(path, object_format.trim())?;
        ensure!(
            ref_digest == after,
            "repository references changed during verification"
        );
    }
    Ok(RepoSnapshot {
        object_format: object_format.trim().to_owned(),
        ref_count,
        ref_digest,
        objects_verified: verify_objects,
    })
}

fn ensure_complete_object_store(path: &Path) -> Result<()> {
    let config = git(path)
        .args([
            "config",
            "--get-regexp",
            "^(extensions\\.partialclone|remote\\..*\\.promisor)$",
        ])
        .output()
        .context("inspect Git promisor configuration")?;
    ensure!(
        config.status.code() == Some(1) && config.stderr.is_empty(),
        "cannot verify a complete object store for {}",
        path.display(),
    );
    let packs = path.join("objects/pack");
    for entry in packs
        .read_dir()
        .with_context(|| format!("read {}", packs.display()))?
    {
        let entry = entry?;
        ensure!(
            entry
                .path()
                .extension()
                .is_none_or(|extension| extension != "promisor"),
            "promisor pack present in {}",
            path.display(),
        );
    }
    Ok(())
}

fn ref_digest(path: &Path, object_format: &str) -> Result<(String, usize)> {
    let head = fs::read(path.join("HEAD")).context("read repository HEAD")?;
    let refs = git_output(
        path,
        &[
            "for-each-ref",
            "--sort=refname",
            "--format=%(refname)%00%(objectname)%00%(symref)",
        ],
    )?;
    let mut digest = Sha256::new();
    for part in [object_format.as_bytes(), &head, &refs] {
        digest.update((part.len() as u64).to_be_bytes());
        digest.update(part);
    }
    Ok((
        hex::encode(digest.finalize()),
        refs.iter().filter(|&&byte| byte == b'\n').count(),
    ))
}

fn git_output(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let output = git(path).args(args).output().context("run Git")?;
    ensure!(
        output.status.success(),
        "git {}: {}",
        args[0],
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(output.stdout)
}
