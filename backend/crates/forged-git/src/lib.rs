mod active_layout;
mod commit;
mod compare;
mod exact_ref;
mod file_change;
mod file_history;
mod file_tree;
mod fork_snapshot;
mod gpg;
mod initial_commit;
mod journal;
mod journal_drain;
mod layout;
mod limits;
mod maintenance;
mod merge_candidate;
mod merge_config;
mod mirror_locks;
pub mod pack_cache;
mod pressure;
mod provision;
mod publication;
mod queue_candidate;
mod read_process;
mod receive;
mod ref_publication;
mod repository_transfer;
mod secret_history;
mod secret_scan;
mod suggestion;
mod tags;
mod wiki;

pub use active_layout::{
    ActiveRepository, RepositoryLayout, change_repository_layout, remove_deleted_repository_layout,
    selected_repository,
};
pub use commit::Commit;
pub use compare::{
    CommitDetail, CommitDiff, CompareError, CompareMode, empty_tree, fork_snapshot_branch,
    valid_branch_name, valid_stored_branch_name,
};
pub use file_change::{
    FileChange, FileChangeBatch, FileChangeError, FileChangeRequest, PreparedFileChange,
};
pub use file_history::BlameLine;
pub use fork_snapshot::{ForkSnapshot, PullRequestVerification};
pub use gpg::{CommitSignature, GpgPublicKey, MAX_GPG_KEY_BYTES};
pub use journal::{
    Phase, ReceiveUpdate, ReceivedPush, RecordedInitialization, RecordedMerge,
    parse_received_updates, record_received_push, record_ref_transaction,
};
pub use journal_drain::{drain_push_journal, wait_for_push};
pub use layout::{CopyState, Layout, LayoutReport, RepoSnapshot, rename_exclusive};
pub use limits::AdmissionStats;
pub use merge_candidate::{
    MergeCandidateError, MergeCandidateRequest, MergeCandidateStyle, PreparedMergeCandidate,
    QueueCandidateRequest,
};
pub use merge_config::MergeDriverPolicy;
pub use mirror_locks::{lock_personal_mirrors_for_read, lock_push_mirror, try_lock_push_mirror};
pub use pressure::{
    adapt_git_concurrency, git_concurrency, io_pressure_samples, record_shared_pack_bytes,
    shared_pack_bytes,
};
pub use provision::{
    PreparedRepository, RepositoryProvisionError, StagedRepository, provision_repository,
    stage_repository_fork, verify_repository_identity,
};
pub use publication::{
    RepositoryPublication, RepositoryPublicationLock, claim_repository_publication,
    pending_repository_publications, try_lock_repository_publications,
    try_lock_repository_snapshot,
};
pub use read_process::{
    ArchiveFormat, GitProcess, GitProtocol, MergeQueueGuard, PackQueueFull, PackTransport,
    ReadRepository, RepositoryReadLock, lock_repository_for_read, lock_repository_merge_queue,
    pack_queue_wait, shared_pack_slot,
};
pub use receive::{
    PushAdmission, ReceiveChannel, ReceiveEnvironment, ReceiveHooks, RepositoryReceivePolicyLock,
    RepositoryReceiveQueueLock, SshCertificateValidity, SshReceiveCredential,
    lock_organization_approval_edit, lock_repository_approval_policy,
    lock_repository_receive_policy, receive_hooks,
};
pub use ref_publication::{PreparedPublication, PublicationError, PullRequestPublication};
pub use repository_transfer::{
    MovedRepository, RepositoryMoveError, move_repository, recover_repository_transfer,
    repository_transfer_pending,
};
pub use secret_history::{
    HistoryBatch, HistoryScanResult, HistorySnapshot, SecretHistoryLock, try_lock_secret_history,
};
pub use secret_scan::{
    PushSecretScan, SecretFinding, git_push_command, scan_commit_message, scan_file_content,
    scan_push_secrets, validated_push_quarantine,
};
pub use suggestion::{PreparedSuggestion, SuggestionError, SuggestionRequest};
pub use tags::{Tag, TagError, valid_tag_name};
pub use wiki::{
    WikiChange, WikiPage, WikiRepository, valid_wiki_page_name, verify_wiki_identity, wiki_path,
    wiki_sibling,
};

use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

const REPOSITORY_LOCATION_LOCKS: &str = ".forged-repo-locations";
const PERSONAL_MIRROR_LOCKS: &str = ".forged-personal-mirrors";

pub async fn lock_lfs_publication(
    root: &Path,
    repo: i64,
    oid: &str,
    timeout: Duration,
) -> Result<File> {
    let prefix = oid.get(..4).context("invalid LFS object ID")?;
    let stripe = (u16::from_str_radix(prefix, 16)? ^ repo as u16) as i64 + 1;
    let root = root.to_owned();
    let lock =
        tokio::task::spawn_blocking(move || open_git_lock(&root, ".forged-lfs-locks", stripe))
            .await??;
    read_process::wait_for_git_lock(&lock, timeout, FileExt::try_lock_exclusive).await?;
    Ok(lock)
}

/// Acquire the repository location lock shared by receives, transfers, and mirroring.
pub fn lock_repository_location(root: &Path, id: i64, timeout: Duration) -> Result<File> {
    lock_git_directory(root, REPOSITORY_LOCATION_LOCKS, id, timeout)
}

pub fn lock_repository_embedding_index(root: &Path, id: i64) -> Result<File> {
    lock_git_directory(root, ".forged-embedding-index", id, Duration::ZERO)
}

pub fn lock_personal_mirrors(root: &Path, user_id: i64, timeout: Duration) -> Result<File> {
    lock_git_directory(root, PERSONAL_MIRROR_LOCKS, user_id, timeout)
}

fn lock_git_directory(root: &Path, namespace: &str, id: i64, timeout: Duration) -> Result<File> {
    let lock = open_git_lock(root, namespace, id)?;
    let start = Instant::now();
    loop {
        match FileExt::try_lock_exclusive(&lock) {
            Ok(()) => return Ok(lock),
            Err(error)
                if error.kind() == io::ErrorKind::WouldBlock && start.elapsed() < timeout =>
            {
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(error) => return Err(error).context("lock Git repository location"),
        }
    }
}

fn open_git_lock(root: &Path, namespace: &str, id: i64) -> Result<File> {
    ensure!(id > 0, "invalid lock ID");
    let directory = root.join(namespace);
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(&directory)?;
    ensure!(
        fs::symlink_metadata(&directory)?.is_dir(),
        "invalid Git lock directory"
    );
    let lock = nofollow_options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(id.to_string()))
        .context("open Git repository location lock")?;
    ensure!(lock.metadata()?.is_file(), "invalid Git lock file");
    Ok(lock)
}

fn nofollow_options() -> OpenOptions {
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    }
    options
}

#[cfg(unix)]
pub fn is_executable(path: &Path) -> bool {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    if !path.is_file() {
        return false;
    }
    let Ok(path) = CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::faccessat(libc::AT_FDCWD, path.as_ptr(), libc::X_OK, libc::AT_EACCESS) == 0 }
}

#[cfg(not(unix))]
pub fn is_executable(path: &Path) -> bool {
    path.is_file() || path.with_extension("exe").is_file()
}

pub fn executable_in_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    std::env::split_paths(&path)
        .map(|dir| dir.join(name))
        .find(|candidate| is_executable(candidate))
        .filter(|candidate| candidate.is_absolute())
}

pub fn git_executable() -> &'static Path {
    static GIT: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();
    GIT.get_or_init(|| executable_in_path("git").unwrap_or_default())
}

static GIT_VERSION: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();

pub fn check_receive_git() -> Result<()> {
    limits::Limits::from_env()?;
    limits::packing()?;
    ensure!(
        git_executable().is_absolute(),
        "Git needs an absolute PATH entry"
    );
    let output = Command::new(git_executable())
        .arg("--version")
        .output()
        .context("Git 2.29 or newer is required for push journaling")?;
    ensure!(output.status.success(), "git --version failed");
    let version = std::str::from_utf8(&output.stdout)?.trim();
    let mut parts = version
        .strip_prefix("git version ")
        .unwrap_or_default()
        .split('.');
    let major = parts.next().and_then(|part| part.parse::<u32>().ok());
    let minor = parts.next().and_then(|part| part.parse::<u32>().ok());
    let parsed = major.zip(minor).context("invalid Git version")?;
    ensure!(
        parsed >= (2, 29),
        "Git 2.29 or newer is required for push journaling (found {version:?})"
    );
    GIT_VERSION.get_or_init(|| parsed);
    Ok(())
}

fn git(path: &Path) -> Command {
    let mut command = Command::new(git_executable());
    for (key, _) in std::env::vars_os() {
        if key.as_encoded_bytes().starts_with(b"GIT_") {
            command.env_remove(key);
        }
    }
    configure_git(&mut command, path);
    command
}

fn configure_git(command: &mut Command, path: &Path) {
    command
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_NO_LAZY_FETCH", "1")
        .arg("--git-dir")
        .arg(path);
}
