mod active_layout;
mod branch_file;
mod commit;
mod compare;
mod file_change;
mod file_history;
mod file_tree;
mod fork_snapshot;
mod gpg;
mod initial_commit;
mod journal;
mod journal_drain;
mod layout;
mod merge_candidate;
mod merge_config;
mod mirror_locks;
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
pub use branch_file::UnusableBranchFile;
pub use commit::Commit;
pub use compare::{
    CommitDetail, CommitDiff, CompareError, CompareMode, fork_snapshot_branch, valid_branch_name,
    valid_stored_branch_name,
};
pub use file_change::{FileChange, FileChangeError, FileChangeRequest, PreparedFileChange};
pub use file_history::BlameLine;
pub use fork_snapshot::ForkSnapshot;
pub use gpg::{CommitSignature, GpgPublicKey, MAX_GPG_KEY_BYTES};
pub use journal::{
    Phase, ReceiveUpdate, ReceivedPush, RecordedInitialization, RecordedMerge,
    parse_received_updates, record_direct_ref_transaction, record_received_push,
    record_ref_transaction,
};
pub use journal_drain::drain_push_journal;
pub use layout::{CopyState, Layout, LayoutReport, RepoSnapshot, rename_exclusive};
pub use merge_candidate::{
    MergeCandidateError, MergeCandidateRequest, MergeCandidateStyle, PreparedMergeCandidate,
    QueueCandidateRequest,
};
pub use merge_config::MergeDriverPolicy;
pub use mirror_locks::{lock_personal_mirrors_for_read, lock_push_mirror, try_lock_push_mirror};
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
    ArchiveFormat, GitProcess, GitProtocol, PackTransport, ReadRepository, RepositoryReadLock,
    lock_repository_for_read, lock_repository_merge_queue,
};
pub use receive::{
    ReceiveEnvironment, RepositoryReceivePolicyLock, RepositoryReceiveQueueLock,
    SshCertificateValidity, SshReceiveCredential, lock_organization_approval_edit,
    lock_repository_approval_policy, lock_repository_receive_policy,
};
pub use ref_publication::{FastForwardPullRequest, PublicationError, PullRequestPublication};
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
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

const REPOSITORY_LOCATION_LOCKS: &str = ".forged-repo-locations";
const PERSONAL_MIRROR_LOCKS: &str = ".forged-personal-mirrors";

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

pub fn check_receive_git() -> Result<()> {
    let output = Command::new("git")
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
    ensure!(
        major.zip(minor).is_some_and(|version| version >= (2, 29)),
        "Git 2.29 or newer is required for push journaling (found {version:?})"
    );
    Ok(())
}

fn git(path: &Path) -> Command {
    let mut command = Command::new("git");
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
