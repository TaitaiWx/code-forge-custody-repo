use crate::receive::RepositoryReceivePolicyLock;
use crate::{
    REPOSITORY_LOCATION_LOCKS, RepositoryLayout, configure_git, open_git_lock, selected_repository,
};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use std::fs::{self, File};
use std::io;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, LazyLock};
use std::time::Duration;
use tempfile::TempDir;
use tokio::io::AsyncReadExt;
use tokio::process::{Child, ChildStderr, ChildStdin, ChildStdout, Command};
use tokio::runtime::Handle;
use tokio::sync::{Semaphore, SemaphorePermit};
use tokio::time::{Instant, sleep, timeout};

const JOURNAL_REF_CONFIG: &str = "transfer.hideRefs=refs/forged/";
const FORK_REF_RECEIVE_CONFIG: &str = "receive.hideRefs=refs/forks/";
const VERIFY_SHUTDOWN_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum GitProtocol {
    V0,
    V1,
    V2,
}

impl GitProtocol {
    fn env_value(self) -> &'static str {
        match self {
            Self::V0 => "version=0",
            Self::V1 => "version=1",
            Self::V2 => "version=2",
        }
    }
}

#[derive(Clone, Copy)]
pub enum PackTransport {
    Http,
    Ssh,
}

#[derive(Clone, Copy)]
pub enum ArchiveFormat {
    TarGz,
    Zip,
}

/// Holds the Git volume's shared location lock while the caller revalidates
/// repository metadata against the database.
pub struct RepositoryReadLock {
    id: i64,
    root: PathBuf,
    location: Arc<File>,
}

pub async fn lock_repository_for_read(
    root: &Path,
    id: i64,
    timeout: Duration,
) -> Result<RepositoryReadLock> {
    let (root, location) = lock_git_shared(root, REPOSITORY_LOCATION_LOCKS, id, timeout)
        .await
        .context("lock Git repository location for reading")?;
    Ok(RepositoryReadLock {
        id,
        root,
        location: Arc::new(location),
    })
}

pub(crate) async fn lock_git_shared(
    root: &Path,
    namespace: &'static str,
    id: i64,
    timeout: Duration,
) -> Result<(PathBuf, File)> {
    lock_git(root, namespace, id, timeout, FileExt::try_lock_shared).await
}

/// Serialize a repository mutation with transfers and policy changes.
pub async fn lock_repository_merge_queue(root: &Path, id: i64, timeout: Duration) -> Result<File> {
    let (_, lock) = lock_git(
        root,
        ".forged-merge-queue",
        id,
        timeout,
        FileExt::try_lock_exclusive,
    )
    .await
    .context("lock repository merge queue")?;
    Ok(lock)
}

pub(crate) async fn lock_git(
    root: &Path,
    namespace: &'static str,
    id: i64,
    timeout: Duration,
    try_lock: fn(&File) -> io::Result<()>,
) -> Result<(PathBuf, File)> {
    let root = root.to_owned();
    let (root, location) = tokio::task::spawn_blocking(move || -> Result<_> {
        let root = root.canonicalize().context("resolve Git storage root")?;
        let location = open_git_lock(&root, namespace, id)?;
        Ok((root, location))
    })
    .await??;
    wait_for_git_lock(&location, timeout, try_lock).await?;
    Ok((root, location))
}

pub(crate) async fn wait_for_git_lock(
    file: &File,
    timeout: Duration,
    try_lock: fn(&File) -> io::Result<()>,
) -> Result<()> {
    let start = Instant::now();
    let mut retry = Duration::from_millis(2);
    loop {
        match try_lock(file) {
            Ok(()) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                let remaining = timeout.saturating_sub(start.elapsed());
                if remaining.is_zero() {
                    return Err(error.into());
                }
                sleep(remaining.min(retry)).await;
                retry = (retry * 2).min(Duration::from_millis(32));
            }
            Err(error) => return Err(error.into()),
        }
    }
}

impl RepositoryReadLock {
    /// Resolve the active storage after the caller has revalidated the catalog entry.
    pub async fn open(&self, namespace: &str, name: &str) -> Result<Option<ReadRepository>> {
        self.open_repository(namespace, name, false).await
    }

    /// Confirm absent storage when retiring pending maintenance work. A
    /// damaged or mismatched directory still requires operator attention.
    pub async fn open_if_present_for_maintenance(
        &self,
        namespace: &str,
        name: &str,
    ) -> Result<Option<ReadRepository>> {
        self.open_repository(namespace, name, true).await
    }

    async fn open_repository(
        &self,
        namespace: &str,
        name: &str,
        maintenance: bool,
    ) -> Result<Option<ReadRepository>> {
        let Self { id, root, location } = self;
        let id = *id;
        let inspection_root = root.clone();
        let catalog_location = (namespace.to_owned(), name.to_owned());
        let path = tokio::task::spawn_blocking(move || -> Result<_> {
            let active = selected_repository(
                &inspection_root,
                id,
                &catalog_location.0,
                &catalog_location.1,
            )?;
            if inspect_repository(&inspection_root, &active.path)? {
                active.verify_identity(id)?;
                Ok(Some(active.path))
            } else {
                if maintenance {
                    ensure!(
                        metadata_if_exists(&active.path)?.is_none(),
                        "active Git repository is invalid"
                    );
                } else {
                    ensure!(
                        active.layout == RepositoryLayout::Slug,
                        "active ID repository is missing or invalid"
                    );
                }
                Ok(None)
            }
        })
        .await??;
        let Some(path) = path else {
            return Ok(None);
        };
        Ok(Some(ReadRepository {
            id,
            root: root.clone(),
            path,
            name: name.to_owned(),
            location: Arc::clone(location),
            candidate_objects: None,
        }))
    }
}

pub struct ReadRepository {
    pub(crate) id: i64,
    pub(crate) root: PathBuf,
    pub(crate) path: PathBuf,
    name: String,
    location: Arc<File>,
    candidate_objects: Option<Arc<TempDir>>,
}

impl ReadRepository {
    pub fn repository_id(&self) -> i64 {
        self.id
    }

    pub(crate) fn require_live_objects(&self) -> Result<()> {
        ensure!(
            self.candidate_objects.is_none(),
            "cannot publish from an unadmitted Git object view"
        );
        Ok(())
    }

    pub(crate) fn inspect_candidate(&self, candidate_objects: Arc<TempDir>) -> Self {
        Self {
            id: self.id,
            root: self.root.clone(),
            path: self.path.clone(),
            name: self.name.clone(),
            location: Arc::clone(&self.location),
            candidate_objects: Some(candidate_objects),
        }
    }

    /// Serialize search and metadata snapshots with post-push indexing.
    /// The shared location lock is already held when taking this lock.
    pub async fn lock_index(&self, timeout: Duration) -> Result<File> {
        let root = self.root.clone();
        let id = self.id;
        let lock =
            tokio::task::spawn_blocking(move || open_git_lock(&root, ".forged-repo-index", id))
                .await??;
        wait_for_git_lock(&lock, timeout, FileExt::try_lock_exclusive)
            .await
            .context("lock Git repository index")?;
        Ok(lock)
    }

    /// Run a fixed Git read command supplied by the server, independently of
    /// transport-level Git protocol negotiation.
    pub async fn read_output(&self, args: &[&str]) -> Result<(ExitStatus, Vec<u8>)> {
        self.spawn_read(args)?.capture_stdout().await
    }

    pub async fn read_listing(&self, args: &[&str]) -> Result<(ExitStatus, Vec<u8>)> {
        self.compare_output(args, crate::file_tree::MAX_TREE_BYTES)
            .await
    }

    /// Read this fully qualified reference without Git's revision search rules.
    pub async fn ref_object_id(&self, reference: &str) -> Result<Option<String>> {
        ensure!(
            reference.starts_with("refs/"),
            "expected a fully qualified Git reference"
        );
        let (status, output) = self
            .read_output(&["show-ref", "--verify", "--hash", reference])
            .await?;
        if status.success() {
            let oid = std::str::from_utf8(&output)?.trim_end();
            ensure!(
                matches!(oid.len(), 40 | 64) && oid.bytes().all(|byte| byte.is_ascii_hexdigit()),
                "invalid Git reference object ID"
            );
            return Ok(Some(oid.to_owned()));
        }
        let (exists, _) = self
            .read_output(&["show-ref", "--verify", "--quiet", reference])
            .await?;
        ensure!(exists.code() == Some(1), "could not read Git reference");
        Ok(None)
    }

    /// For policy checks, require the named branch to own the revision.
    /// A symbolic branch can redirect to a separately writable branch.
    pub async fn direct_ref_object_id(&self, reference: &str) -> Result<Option<String>> {
        ensure!(
            reference.starts_with("refs/"),
            "expected a fully qualified Git reference"
        );
        let (status, _) = self
            .read_output(&["symbolic-ref", "--quiet", reference])
            .await?;
        match status.code() {
            Some(0) => Ok(None),
            Some(1) => self.ref_object_id(reference).await,
            _ => anyhow::bail!("could not inspect Git reference"),
        }
    }

    pub async fn object_sizes(&self, ids: &str) -> Result<Vec<u64>> {
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        let mut count = 0;
        for oid in ids.lines() {
            ensure!(
                crate::journal::valid_object_id(oid),
                "invalid Git object ID"
            );
            count += 1;
        }
        let child = self.spawn_read_with_input(&["cat-file", "--batch-check=%(objectsize)"])?;
        let (status, sizes) =
            crate::merge_candidate::run_bounded(child, count as u64 * 24, Some(ids.as_bytes()))
                .await?;
        ensure!(status.success(), "could not inspect Git object sizes");
        let values = std::str::from_utf8(&sizes)?
            .lines()
            .map(str::parse)
            .collect::<Result<Vec<_>, _>>()?;
        ensure!(values.len() == count, "incomplete Git object sizes");
        Ok(values)
    }

    pub fn spawn_read(&self, args: &[&str]) -> Result<GitProcess> {
        let mut command = self.command();
        command.args(args);
        self.spawn(command)
    }

    pub fn spawn_read_with_input(&self, args: &[&str]) -> Result<GitProcess> {
        let mut command = self.command();
        command.args(args).stdin(Stdio::piped());
        self.spawn(command)
    }

    pub(crate) fn spawn_source_verifier(&self) -> Result<GitProcess> {
        let mut command = self.command();
        command
            .args(["update-ref", "--no-deref", "--stdin"])
            .stdin(Stdio::piped())
            .kill_on_drop(false);
        let mut process = self.spawn(command)?;
        process.finish_on_eof = true;
        Ok(process)
    }

    pub fn spawn_fsck(&self) -> Result<GitProcess> {
        let mut command = self.command();
        command
            .args(["fsck", "--no-progress", "--no-dangling"])
            .stderr(Stdio::piped());
        self.spawn(command)
    }

    pub fn advertise_upload_pack(&self, protocol: Option<GitProtocol>) -> Result<GitProcess> {
        self.start_upload_pack(protocol, PackTransport::Http, true)
    }

    pub async fn spawn_upload_pack(
        &self,
        protocol: Option<GitProtocol>,
        transport: PackTransport,
    ) -> Result<GitProcess> {
        self.schedule_pack(|| self.start_upload_pack(protocol, transport, false))
            .await
    }

    pub async fn spawn_source_pack(&self) -> Result<GitProcess> {
        self.schedule_pack(|| {
            self.spawn_read_with_input(&[
                "-c",
                "pack.threads=1",
                "pack-objects",
                "--stdout",
                "--revs",
            ])
        })
        .await
    }

    async fn schedule_pack(
        &self,
        start: impl FnOnce() -> Result<GitProcess>,
    ) -> Result<GitProcess> {
        static SLOTS: LazyLock<Semaphore> = LazyLock::new(|| {
            let cpus = std::thread::available_parallelism().map_or(1, usize::from);
            // Upload sessions alternate between network I/O and single-threaded packing.
            Semaphore::new(cpus.saturating_mul(2).clamp(2, 32))
        });
        let permit = timeout(Duration::from_secs(30), SLOTS.acquire())
            .await
            .context("Git pack queue full")??;
        let mut process = start()?;
        process.pack_slot = Some(permit);
        Ok(process)
    }

    fn start_upload_pack(
        &self,
        protocol: Option<GitProtocol>,
        transport: PackTransport,
        advertise: bool,
    ) -> Result<GitProcess> {
        ensure!(
            self.candidate_objects.is_none(),
            "cannot serve staged merge objects"
        );
        let mut command = self.command();
        command.args([
            "-c",
            "pack.threads=1",
            "-c",
            "uploadpack.allowTipSHA1InWant=false",
            "-c",
            "uploadpack.allowReachableSHA1InWant=false",
            "-c",
            "uploadpack.allowAnySHA1InWant=false",
            "-c",
            "uploadpack.allowRefInWant=false",
            "upload-pack",
            "--strict",
        ]);
        match transport {
            PackTransport::Http => command.arg("--stateless-rpc"),
            PackTransport::Ssh => command.stderr(Stdio::piped()),
        };
        if let Some(protocol) = protocol {
            command.env("GIT_PROTOCOL", protocol.env_value());
        }
        if advertise {
            command.arg("--advertise-refs");
        } else {
            command.stdin(Stdio::piped());
        }
        command.arg(&self.path);
        self.spawn(command)
    }

    /// Resolve a literal branch, tag, fork snapshot, HEAD or object ID. Use a
    /// fully qualified branch or tag candidate so Git's DWIM order is explicit.
    pub async fn resolve_commit(&self, reference: &str) -> Result<Option<String>> {
        if reference.is_empty() || reference == "HEAD" {
            return self.resolve_candidate("HEAD").await;
        }
        if object_id(reference) {
            return self.resolve_candidate(reference).await;
        }
        if !literal_ref(reference) {
            return Ok(None);
        }
        if reference.starts_with("refs/") {
            if reference.starts_with("refs/heads/")
                || reference.starts_with("refs/tags/")
                || reference.starts_with("refs/forks/")
            {
                return self.resolve_candidate(reference).await;
            }
            return Ok(None);
        }
        for prefix in ["refs/heads/", "refs/tags/"] {
            if let Some(hash) = self
                .resolve_candidate(&format!("{prefix}{reference}"))
                .await?
            {
                return Ok(Some(hash));
            }
        }
        if (4..=64).contains(&reference.len()) && is_hex(reference) {
            return self.resolve_candidate(reference).await;
        }
        Ok(None)
    }

    pub(crate) async fn resolve_candidate(&self, reference: &str) -> Result<Option<String>> {
        let mut command = self.command();
        command
            .args(["rev-parse", "--verify", "--quiet", "--end-of-options"])
            .arg(format!("{reference}^{{commit}}"));
        let (status, bytes) = self.spawn(command)?.capture_stdout().await?;
        if status.code() == Some(1) {
            return Ok(None);
        }
        ensure!(status.success(), "git rev-parse failed: {status}");
        let hash = String::from_utf8(bytes)?;
        let hash = hash.trim_end_matches('\n');
        ensure!(
            object_id(hash),
            "git rev-parse returned an invalid object ID"
        );
        Ok(Some(hash.to_owned()))
    }

    pub fn spawn_archive(&self, commit: &str, format: ArchiveFormat) -> Result<GitProcess> {
        ensure!(object_id(commit), "invalid archive commit ID");
        // Archive the raw tree without loading tracked export attributes
        // or configured smudge and compression commands.
        let metadata = tempfile::tempdir().context("create archive metadata directory")?;
        let git_directory = metadata.path().canonicalize()?;
        fs::create_dir(git_directory.join("refs"))?;
        fs::write(git_directory.join("HEAD"), "ref: refs/heads/archive\n")?;
        let config = if commit.len() == 64 {
            "[core]\nrepositoryformatversion = 1\nbare = true\n[extensions]\nobjectformat = sha256\n"
        } else {
            "[core]\nrepositoryformatversion = 0\nbare = true\n"
        };
        fs::write(git_directory.join("config"), config)?;
        let mut command = read_command_for_path(&git_directory);
        command.env("GIT_OBJECT_DIRECTORY", self.path.join("objects"));
        command.args([
            "-c",
            "core.attributesFile=/dev/null",
            "-c",
            "tar.umask=0022",
        ]);
        let format = match format {
            ArchiveFormat::TarGz => "tar.gz",
            ArchiveFormat::Zip => "zip",
        };
        command
            .arg("archive")
            .arg("--worktree-attributes")
            .arg(format!("--format={format}"))
            .arg(format!("--prefix={}-{}/", self.name, &commit[..7]))
            .args([commit, "--"]);
        let mut process = self.spawn(command)?;
        process.temporary_directory = Some(metadata);
        Ok(process)
    }

    fn command(&self) -> Command {
        let mut command = read_command_for_path(&self.path);
        if let Some(candidate) = &self.candidate_objects {
            command.env("GIT_OBJECT_DIRECTORY", candidate.path()).env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                crate::secret_scan::quote_object_path(&self.path.join("objects")),
            );
        }
        command
    }

    pub(crate) fn spawn(&self, mut command: Command) -> Result<GitProcess> {
        Ok(GitProcess {
            child: Some(command.spawn().context("start Git process")?),
            location: Arc::clone(&self.location),
            runtime: Handle::current(),
            temporary_directory: None,
            receive_policy: None,
            publication_lock: None,
            candidate_objects: self.candidate_objects.clone(),
            source_verification: None,
            pack_slot: None,
            finish_on_eof: false,
        })
    }
}

fn read_command_for_path(path: &Path) -> Command {
    let mut command = command_for_path(path);
    command.args(["-c", "core.hooksPath=/dev/null"]);
    command
}

pub(crate) fn command_for_path(path: &Path) -> Command {
    let mut command = std::process::Command::new("git");
    command.env_clear().env("LC_ALL", "C").current_dir(path);
    for key in ["PATH", "TMPDIR"] {
        if let Some(value) = std::env::var_os(key) {
            command.env(key, value);
        }
    }
    configure_git(&mut command, path);
    let mut command = Command::from(command);
    command
        .args([
            "-c",
            JOURNAL_REF_CONFIG,
            "-c",
            FORK_REF_RECEIVE_CONFIG,
            "-c",
            "core.fsmonitor=false",
            "-c",
            "pack.threads=2",
            "-c",
            "pack.windowMemory=32m",
            "-c",
            "pack.deltaCacheSize=16m",
        ])
        .env("GIT_ALLOW_PROTOCOL", "")
        .env("GIT_ATTR_NOSYSTEM", "1")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    command
}

/// Owns a Git subprocess and pins its repository location until it exits.
pub struct GitProcess {
    child: Option<Child>,
    location: Arc<File>,
    runtime: Handle,
    temporary_directory: Option<TempDir>,
    receive_policy: Option<RepositoryReceivePolicyLock>,
    publication_lock: Option<Arc<File>>,
    candidate_objects: Option<Arc<TempDir>>,
    source_verification: Option<Box<GitProcess>>,
    pack_slot: Option<SemaphorePermit<'static>>,
    finish_on_eof: bool,
}

impl GitProcess {
    pub(crate) fn hold_receive_resources(
        &mut self,
        hooks: TempDir,
        policy: RepositoryReceivePolicyLock,
    ) {
        self.hold_temporary_directory(hooks);
        self.receive_policy = Some(policy);
    }

    pub(crate) fn hold_temporary_directory(&mut self, directory: TempDir) {
        self.temporary_directory = Some(directory);
    }

    pub(crate) fn hold_publication_lock(&mut self, lock: Arc<File>) {
        self.publication_lock = Some(lock);
    }

    pub(crate) fn hold_candidate_scratch(&mut self, directory: Arc<TempDir>) {
        self.candidate_objects = Some(directory);
    }

    pub(crate) fn hold_source_verification(&mut self, verification: GitProcess) {
        self.source_verification = Some(Box::new(verification));
    }

    pub(crate) fn verification_pipes(&mut self) -> Option<(&mut ChildStdin, &mut ChildStdout)> {
        let child = self.child.as_mut()?;
        Some((child.stdin.as_mut()?, child.stdout.as_mut()?))
    }

    pub fn take_stdin(&mut self) -> Option<ChildStdin> {
        self.child.as_mut()?.stdin.take()
    }

    pub fn take_stdout(&mut self) -> Option<ChildStdout> {
        self.child.as_mut()?.stdout.take()
    }

    pub fn take_stderr(&mut self) -> Option<ChildStderr> {
        self.child.as_mut()?.stderr.take()
    }

    pub async fn wait(&mut self) -> io::Result<ExitStatus> {
        let child = self
            .child
            .as_mut()
            .ok_or_else(|| io::Error::other("Git process was already reaped"))?;
        let status = child.wait().await?;
        self.child = None;
        self.pack_slot = None;
        Ok(status)
    }

    pub(crate) async fn terminate_and_wait(&mut self) -> io::Result<()> {
        if let Some(child) = &mut self.child {
            kill_process_group(child);
            self.wait().await?;
        }
        Ok(())
    }

    pub(crate) async fn capture_stdout(mut self) -> Result<(ExitStatus, Vec<u8>)> {
        let mut output = Vec::new();
        self.take_stdout()
            .context("Git process has no stdout")?
            .read_to_end(&mut output)
            .await?;
        Ok((self.wait().await?, output))
    }
}

impl Drop for GitProcess {
    fn drop(&mut self) {
        let Some(mut child) = self.child.take() else {
            return;
        };
        let pack_slot = self.pack_slot.take();
        let finish_on_eof = self.finish_on_eof;
        if finish_on_eof {
            // EOF lets a verify-only transaction clear its Git ref lockfiles.
            drop(child.stdin.take());
        } else {
            // Cancel Git and its subprocesses before releasing their resources.
            kill_process_group(&mut child);
        }
        let location = Arc::clone(&self.location);
        let temporary_directory = self.temporary_directory.take();
        let receive_policy = self.receive_policy.take();
        let publication_lock = self.publication_lock.take();
        let candidate_objects = self.candidate_objects.take();
        let source_verification = self.source_verification.take();
        self.runtime.spawn(async move {
            let exited = if finish_on_eof {
                timeout(VERIFY_SHUTDOWN_TIMEOUT, child.wait()).await
            } else {
                Ok(child.wait().await)
            };
            if !matches!(exited, Ok(Ok(_))) {
                kill_process_group(&mut child);
                let _ = child.wait().await;
            }
            drop(pack_slot);
            drop(temporary_directory);
            drop(receive_policy);
            drop(publication_lock);
            drop(candidate_objects);
            drop(source_verification);
            drop(location);
        });
    }
}

fn kill_process_group(child: &mut Child) {
    #[cfg(unix)]
    if let Some(pid) = child.id().and_then(|pid| libc::pid_t::try_from(pid).ok()) {
        // Spawn configures a private process group with this child's PID.
        unsafe { libc::kill(-pid, libc::SIGKILL) };
    }
    let _ = child.start_kill();
}

pub(crate) fn inspect_repository(root: &Path, path: &Path) -> Result<bool> {
    let mut candidate = root.to_path_buf();
    for component in path.strip_prefix(root)?.components() {
        candidate.push(component);
        match fs::symlink_metadata(&candidate) {
            Ok(metadata) => ensure!(metadata.is_dir(), "invalid Git repository directory"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error).context("inspect Git repository directory"),
        }
    }

    for entry in ["HEAD", "config", "packed-refs"] {
        if let Some(metadata) = metadata_if_exists(&path.join(entry))? {
            ensure!(metadata.is_file(), "invalid Git repository {entry}");
        } else if entry == "HEAD" {
            return Ok(false);
        }
    }
    for entry in ["objects", "objects/info", "objects/pack", "refs"] {
        if let Some(metadata) = metadata_if_exists(&path.join(entry))? {
            ensure!(metadata.is_dir(), "invalid Git repository {entry}");
        } else if entry == "objects" {
            return Ok(false);
        }
    }
    for dependency in ["commondir", "objects/info/alternates"] {
        ensure!(
            metadata_if_exists(&path.join(dependency))?.is_none(),
            "Git repository uses a separate object store"
        );
    }
    Ok(true)
}

fn metadata_if_exists(path: &Path) -> io::Result<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && is_hex(value)
}

fn is_hex(value: &str) -> bool {
    value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn literal_ref(value: &str) -> bool {
    !value.contains([' ', '~', '^', ':', '?', '*', '[', '\\'])
        && !value.contains("..")
        && !value.contains("@{")
        && !value.chars().any(char::is_control)
        && value.split('/').all(|part| {
            !part.is_empty()
                && !part.starts_with('.')
                && !part.ends_with('.')
                && !part.ends_with(".lock")
        })
}
