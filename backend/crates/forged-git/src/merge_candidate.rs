use std::{
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::{ExitStatus, Stdio},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, SecondsFormat, Utc};
use tempfile::{Builder, TempDir};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Command,
    sync::Semaphore,
    task::spawn_blocking,
    time::timeout,
};

use crate::{
    GitProcess, ReadRepository,
    journal::{valid_object_id, zero_oid},
    layout::create_private_dir,
    merge_config::{MergeConfig, MergeDriverPolicy},
    nofollow_options,
    secret_scan::{quote_object_path, validated_push_quarantine},
};

const MAX_TREE_BYTES: u64 = 512 << 20;
const MAX_TREE_FILES: usize = 50_000;
const MAX_TREE_OUTPUT: u64 = 12 << 20;
const MAX_REBASE_COMMITS: usize = 512;
const MAX_PACK_BYTES: u64 = 256 << 20;
const MAX_PACK_OBJECTS: u32 = 100_000;
const COMMAND_DEADLINE: Duration = Duration::from_secs(30);
const PACK_DEADLINE: Duration = Duration::from_secs(45);
static MERGE_CANDIDATES: Semaphore = Semaphore::const_new(2);

#[derive(Clone, Copy, Debug)]
pub enum MergeCandidateStyle {
    Squash,
    Rebase,
}

pub struct MergeCandidateRequest<'a> {
    pub style: MergeCandidateStyle,
    pub before: &'a str,
    pub head: &'a str,
    pub message: &'a str,
    pub author_name: &'a str,
    pub author_email: &'a str,
    pub drivers: &'a MergeDriverPolicy,
}

pub struct QueueCandidateRequest<'a> {
    pub before: &'a str,
    pub head: &'a str,
    pub message: &'a str,
    pub author_name: &'a str,
    pub author_email: &'a str,
    pub at: DateTime<Utc>,
    pub drivers: &'a MergeDriverPolicy,
}

#[derive(Debug)]
pub enum MergeCandidateError {
    Busy,
    Conflict,
    NoChanges,
    Limit,
    CustomDriver,
}

impl fmt::Display for MergeCandidateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "merge preparation capacity is in use",
            Self::Conflict => "merge cannot be applied cleanly",
            Self::NoChanges => "merge has no changes to commit",
            Self::Limit => "merge preparation exceeds its resource limit",
            Self::CustomDriver => "repository uses an unapproved merge driver or a checkout filter",
        })
    }
}

impl std::error::Error for MergeCandidateError {}

pub struct PreparedMergeCandidate {
    inspection: ReadRepository,
    quarantine: Arc<TempDir>,
    oid: String,
    pack: Option<String>,
    keep: Option<PackKeep>,
    _permit: tokio::sync::SemaphorePermit<'static>,
}

impl PreparedMergeCandidate {
    pub fn oid(&self) -> &str {
        &self.oid
    }

    pub fn quarantine(&self) -> &Path {
        self.quarantine.path()
    }

    /// Read immutable objects for review policy without making them available
    /// to another Git session. This view cannot serve upload-pack.
    pub fn repository(&self) -> &ReadRepository {
        &self.inspection
    }

    /// Install the admitted pack without publishing any refs. Keep this
    /// candidate alive until the caller's reference transaction has finished.
    pub async fn promote(&mut self) -> Result<()> {
        let Some(hash) = self.pack.as_ref().filter(|_| self.keep.is_none()) else {
            return Ok(());
        };
        let objects = self.inspection.path.join("objects");
        let staged = self.quarantine.path().join("pack");
        let hash = hash.clone();
        self.keep = Some(
            spawn_blocking(move || promote_pack(&objects, &staged, &hash))
                .await
                .context("join merge pack promotion")??,
        );
        Ok(())
    }
}

impl ReadRepository {
    /// Stage a merge from the supplied fixed commits. Repository paths and
    /// active refs remain unchanged until the caller admits the result.
    pub async fn prepare_pull_request_merge(
        &self,
        request: MergeCandidateRequest<'_>,
    ) -> Result<PreparedMergeCandidate> {
        let permit = MERGE_CANDIDATES
            .try_acquire()
            .map_err(|_| MergeCandidateError::Busy)?;
        let MergeCandidateRequest {
            style,
            before,
            head,
            message,
            author_name,
            author_email,
            drivers,
        } = request;
        ensure!(
            valid_object_id(before)
                && valid_object_id(head)
                && before.len() == head.len()
                && !zero_oid(before)
                && !zero_oid(head),
            "invalid merge input object IDs"
        );
        ensure!(
            message.len() <= 256 * 1024 && !message.contains('\0'),
            "invalid merge message"
        );
        self.check_receive_hooks().await?;
        let merge = MergeConfig::read(self, drivers).await?;
        verify_scratch_inputs(
            self,
            before,
            head,
            matches!(style, MergeCandidateStyle::Rebase),
        )
        .await?;
        let (mut env, quarantine) = new_scratch(
            self,
            head.len(),
            identity_field(author_name, "forged"),
            identity_field(author_email, "forged@localhost"),
        )
        .await?;
        env.configure_merge(merge).await?;

        let checkout = match style {
            MergeCandidateStyle::Squash => before,
            MergeCandidateStyle::Rebase => head,
        };
        let (status, _) = env
            .run(
                self,
                &[
                    "checkout",
                    "--quiet",
                    "--detach",
                    "--no-recurse-submodules",
                    checkout,
                ],
                None,
            )
            .await?;
        ensure!(status.success(), "could not check out merge commit");

        match style {
            MergeCandidateStyle::Squash => {
                let (status, _) = env
                    .run(
                        self,
                        &[
                            "merge",
                            "--squash",
                            "--no-commit",
                            "--no-edit",
                            "--no-stat",
                            "--no-autostash",
                            head,
                        ],
                        None,
                    )
                    .await?;
                if !status.success() {
                    return Err(MergeCandidateError::Conflict.into());
                }
                let (status, _) = env
                    .run(
                        self,
                        &[
                            "diff",
                            "--cached",
                            "--quiet",
                            "--exit-code",
                            "--no-ext-diff",
                        ],
                        None,
                    )
                    .await?;
                match status.code() {
                    Some(0) => return Err(MergeCandidateError::NoChanges.into()),
                    Some(1) => {}
                    _ => anyhow::bail!("could not inspect squash result"),
                }
                let (status, _) = env
                    .run(
                        self,
                        &[
                            "commit",
                            "--quiet",
                            "--no-gpg-sign",
                            "--no-verify",
                            "--cleanup=verbatim",
                            "--file=-",
                        ],
                        Some(message.as_bytes()),
                    )
                    .await?;
                ensure!(status.success(), "could not commit the squash result");
            }
            MergeCandidateStyle::Rebase => {
                let (status, _) = env
                    .run(
                        self,
                        &[
                            "rebase",
                            "--quiet",
                            "--merge",
                            "--no-autostash",
                            "--no-gpg-sign",
                            before,
                        ],
                        None,
                    )
                    .await?;
                if !status.success() {
                    return Err(MergeCandidateError::Conflict.into());
                }
            }
        }
        let (status, result) = env
            .run(self, &["rev-parse", "--verify", "HEAD^{commit}"], None)
            .await?;
        ensure!(status.success(), "could not resolve merge result");
        let oid = std::str::from_utf8(&result)?.trim_end().to_owned();
        ensure!(
            valid_object_id(&oid) && oid.len() == head.len() && !zero_oid(&oid),
            "invalid merge result"
        );

        stage_candidate(self, &env, quarantine, oid, &[before, head], permit).await
    }

    /// Check the installed Git and repository's merge configuration without
    /// changing visible refs or objects.
    pub async fn check_merge_queue_support(
        &self,
        base: &str,
        drivers: &MergeDriverPolicy,
    ) -> Result<()> {
        self.require_live_objects()?;
        ensure!(
            valid_object_id(base) && !zero_oid(base),
            "invalid merge queue base ID"
        );
        let _permit = MERGE_CANDIDATES
            .try_acquire()
            .map_err(|_| MergeCandidateError::Busy)?;
        let merge = MergeConfig::read(self, drivers).await?;
        let (mut scratch, _quarantine) =
            new_scratch(self, base.len(), "Forge", "forged@localhost").await?;
        scratch.configure_merge(merge).await?;
        scratch.merge_tree(self, base, base).await?;
        Ok(())
    }

    /// Build the queue's fixed result without exposing any refs or objects to
    /// other readers. The timestamp and commit metadata mirror Go's queue.
    pub async fn prepare_merge_queue_candidate(
        &self,
        request: QueueCandidateRequest<'_>,
    ) -> Result<PreparedMergeCandidate> {
        self.require_live_objects()?;
        let permit = MERGE_CANDIDATES
            .try_acquire()
            .map_err(|_| MergeCandidateError::Busy)?;
        let QueueCandidateRequest {
            before,
            head,
            message,
            author_name,
            author_email,
            at,
            drivers,
        } = request;
        ensure!(
            valid_object_id(before)
                && valid_object_id(head)
                && before.len() == head.len()
                && !zero_oid(before)
                && !zero_oid(head),
            "invalid merge queue input object IDs"
        );
        ensure!(
            message.len() <= 256 * 1024 && !message.contains('\0'),
            "invalid merge queue message"
        );
        if before == head {
            return Err(MergeCandidateError::NoChanges.into());
        }
        let (base_commit, head_commit) = timeout(COMMAND_DEADLINE, async {
            tokio::try_join!(self.resolve_commit(before), self.resolve_commit(head))
        })
        .await
        .context("resolve merge queue parents timed out")??;
        ensure!(
            base_commit.as_deref() == Some(before) && head_commit.as_deref() == Some(head),
            "merge queue parents are not available as exact commits"
        );
        self.check_receive_hooks().await?;
        let merge = MergeConfig::read(self, drivers).await?;
        verify_scratch_inputs(self, before, head, false).await?;
        let author = identity_field(author_name, "forged");
        let fallback_email = format!("{author}@users.noreply.localhost");
        let email = identity_field(author_email, &fallback_email);
        let (mut scratch, quarantine) = new_scratch(self, head.len(), author, email).await?;
        scratch.configure_merge(merge).await?;
        let tree = scratch.merge_tree(self, before, head).await?;
        let mut tree_size = scratch.command(true);
        tree_size.args(["ls-tree", "-rlz", "--full-tree", &tree]);
        let (status, tree_entries) = run_git(
            self.spawn(tree_size)?,
            &scratch.directory,
            MAX_TREE_OUTPUT,
            None,
        )
        .await?;
        ensure!(status.success(), "could not inspect merge queue tree");
        verify_checkout_tree(&tree_entries)?;

        let date = at.to_rfc3339_opts(SecondsFormat::Secs, true);
        let mut commit = scratch.command(true);
        commit
            .args(["commit-tree", &tree, "-p", before, "-p", head])
            .env("GIT_AUTHOR_NAME", author)
            .env("GIT_AUTHOR_EMAIL", email)
            .env("GIT_AUTHOR_DATE", &date)
            .env("GIT_COMMITTER_NAME", "Forge")
            .env("GIT_COMMITTER_EMAIL", "forged@localhost")
            .env("GIT_COMMITTER_DATE", date)
            .stdin(Stdio::piped());
        let (status, oid) = run_git(
            self.spawn(commit)?,
            &scratch.directory,
            1024,
            Some(message.as_bytes()),
        )
        .await?;
        ensure!(status.success(), "could not commit merge queue result");
        let oid = std::str::from_utf8(&oid)?.trim_end().to_owned();
        ensure!(
            valid_object_id(&oid) && oid.len() == head.len() && !zero_oid(&oid),
            "invalid merge queue result"
        );
        stage_candidate(self, &scratch, quarantine, oid, &[before, head], permit).await
    }
}

pub(crate) async fn new_scratch<'a>(
    git: &ReadRepository,
    oid_len: usize,
    author_name: &'a str,
    author_email: &'a str,
) -> Result<(Scratch<'a>, TempDir)> {
    let root = git.root.clone();
    let path = git.path.clone();
    let (scratch, quarantine) = spawn_blocking(move || create_staging(&root, &path))
        .await
        .context("join merge directory preparation")??;
    let format = if oid_len == 64 {
        "--object-format=sha256"
    } else {
        "--object-format=sha1"
    };
    let scratch = Scratch {
        directory: Arc::new(scratch),
        live_objects: git.path.join("objects"),
        author_name,
        author_email,
        merge: MergeConfig::default(),
    };
    let mut init = scratch.command(false);
    init.args(["init", "--quiet", "--template=", format]);
    let (status, _) = run_git(git.spawn(init)?, &scratch.directory, 1024, None).await?;
    ensure!(status.success(), "could not initialize merge checkout");
    Ok((scratch, quarantine))
}

pub(crate) async fn stage_candidate(
    git: &ReadRepository,
    scratch: &Scratch<'_>,
    quarantine: TempDir,
    oid: String,
    inputs: &[&str],
    permit: tokio::sync::SemaphorePermit<'static>,
) -> Result<PreparedMergeCandidate> {
    let quarantine = Arc::new(quarantine);
    let inspection = git.inspect_candidate(Arc::clone(&quarantine));
    let pack = stage_pack(git, &inspection, scratch, &quarantine, &oid, inputs).await?;
    let visible = timeout(COMMAND_DEADLINE, inspection.resolve_candidate(&oid))
        .await
        .context("inspect merge result timed out")??;
    ensure!(
        visible.as_deref() == Some(oid.as_str()),
        "staged merge result unavailable"
    );
    Ok(PreparedMergeCandidate {
        inspection,
        quarantine,
        oid,
        pack,
        keep: None,
        _permit: permit,
    })
}

pub(crate) fn identity_field<'a>(value: &'a str, fallback: &'a str) -> &'a str {
    if value.trim().is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        fallback
    } else {
        value
    }
}

fn create_staging(root: &Path, repo: &Path) -> Result<(TempDir, TempDir)> {
    let parent = root.join(".forged-merge-staging");
    create_private_dir(&parent)?;
    let scratch = Builder::new().prefix("worktree-").tempdir_in(parent)?;
    let objects = repo.join("objects");
    ensure!(
        fs::symlink_metadata(&objects)?.is_dir(),
        "invalid repository object directory"
    );
    let quarantine = Builder::new()
        .prefix("incoming-")
        .rand_bytes(6)
        .tempdir_in(objects)?;
    validated_push_quarantine(repo, Some(quarantine.path()))?;
    Ok((scratch, quarantine))
}

pub(crate) struct Scratch<'a> {
    directory: Arc<TempDir>,
    live_objects: PathBuf,
    author_name: &'a str,
    author_email: &'a str,
    merge: MergeConfig,
}

impl Scratch<'_> {
    async fn configure_merge(&mut self, merge: MergeConfig) -> Result<()> {
        merge.install_attributes(self.directory.path()).await?;
        self.merge = merge;
        Ok(())
    }

    fn command(&self, objects: bool) -> Command {
        let mut command = Command::new("git");
        command
            .env_clear()
            .current_dir(self.directory.path())
            .env("LC_ALL", "C")
            .env("HOME", self.directory.path())
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_ATTR_NOSYSTEM", "1")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_EDITOR", "true")
            .env("GIT_SEQUENCE_EDITOR", "true")
            .env("GIT_COMMITTER_NAME", self.author_name)
            .env("GIT_COMMITTER_EMAIL", self.author_email)
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.attributesFile=/dev/null",
                "-c",
                "core.autocrlf=false",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "commit.gpgSign=false",
                "-c",
                "submodule.recurse=false",
                "-c",
                "maintenance.auto=false",
                "-c",
                "gc.auto=0",
            ])
            .arg("-c")
            .arg(format!("user.name={}", self.author_name))
            .arg("-c")
            .arg(format!("user.email={}", self.author_email))
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        self.merge.apply(&mut command);
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        if objects {
            command.env(
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                quote_object_path(&self.live_objects),
            );
        }
        #[cfg(unix)]
        command.process_group(0);
        command
    }

    async fn merge_tree(&self, git: &ReadRepository, base: &str, head: &str) -> Result<String> {
        let (status, result) = self
            .run(git, &["merge-tree", "--write-tree", base, head], None)
            .await?;
        if status.code() == Some(1) {
            return Err(MergeCandidateError::Conflict.into());
        }
        ensure!(status.success(), "could not prepare merge queue tree");
        let tree = std::str::from_utf8(&result)?.trim_end();
        ensure!(
            valid_object_id(tree) && tree.len() == head.len() && !zero_oid(tree),
            "invalid merge queue tree"
        );
        Ok(tree.to_owned())
    }

    pub(crate) async fn run(
        &self,
        git: &ReadRepository,
        args: &[&str],
        input: Option<&[u8]>,
    ) -> Result<(ExitStatus, Vec<u8>)> {
        let mut command = self.command(true);
        command.args(args);
        if input.is_some() {
            command.stdin(Stdio::piped());
        }
        run_git(git.spawn(command)?, &self.directory, 256 * 1024, input).await
    }
}

async fn verify_scratch_inputs(
    git: &ReadRepository,
    before: &str,
    head: &str,
    rebase: bool,
) -> Result<()> {
    bound_checkout(git, before).await?;
    if head != before {
        bound_checkout(git, head).await?;
    }
    if rebase {
        let limit = format!("--max-count={}", MAX_REBASE_COMMITS + 1);
        let (status, list) = bounded_read(
            git,
            &["rev-list", &limit, head, &format!("^{before}"), "--"],
            64 * 1024,
        )
        .await?;
        ensure!(status.success(), "could not inspect commits to rebase");
        if std::str::from_utf8(&list)?.lines().count() > MAX_REBASE_COMMITS {
            return Err(MergeCandidateError::Limit.into());
        }
        // Rebase replays intermediate versions too, including files deleted
        // from the final source tree. Limit that input before running Git.
        bound_rebase_objects(git, before, head).await?;
    }
    Ok(())
}

async fn bound_checkout(git: &ReadRepository, tip: &str) -> Result<()> {
    let (status, tree) = bounded_read(
        git,
        &["ls-tree", "-rlz", "--full-tree", tip],
        MAX_TREE_OUTPUT,
    )
    .await?;
    ensure!(status.success(), "could not inspect merge tree");
    verify_checkout_tree(&tree)
}

fn verify_checkout_tree(tree: &[u8]) -> Result<()> {
    let mut bytes = 0_u64;
    for (index, entry) in tree
        .split(|byte| *byte == 0)
        .filter(|entry| !entry.is_empty())
        .enumerate()
    {
        let meta = entry
            .split(|byte| *byte == b'\t')
            .next()
            .context("invalid tree entry")?;
        let size = std::str::from_utf8(meta)?
            .split_ascii_whitespace()
            .nth(3)
            .context("missing tree entry size")?;
        if size != "-" {
            bytes = bytes
                .checked_add(size.parse::<u64>()?)
                .context("merge tree is too large")?;
        }
        if index >= MAX_TREE_FILES || bytes > MAX_TREE_BYTES {
            return Err(MergeCandidateError::Limit.into());
        }
    }
    Ok(())
}

async fn bound_rebase_objects(git: &ReadRepository, before: &str, head: &str) -> Result<()> {
    let (status, oids) = bounded_read(
        git,
        &[
            "rev-list",
            "--objects",
            "--no-object-names",
            head,
            &format!("^{before}"),
            "--",
        ],
        u64::from(MAX_PACK_OBJECTS) * 65,
    )
    .await?;
    ensure!(status.success(), "could not inspect rebase object range");
    if oids.is_empty() {
        return Ok(());
    }
    let oids = std::str::from_utf8(&oids)?;
    let mut count = 0;
    for oid in oids.lines() {
        ensure!(
            oid.len() == head.len() && valid_object_id(oid),
            "invalid rebase input object ID"
        );
        count += 1;
        if count > MAX_PACK_OBJECTS {
            return Err(MergeCandidateError::Limit.into());
        }
    }
    let child = git.spawn_read_with_input(&["cat-file", "--batch-check=%(objectsize)"])?;
    let (status, sizes) = run_bounded(child, u64::from(count) * 24, Some(oids.as_bytes())).await?;
    ensure!(status.success(), "could not inspect rebase object sizes");
    let mut bytes = 0_u64;
    let mut lines = 0;
    for size in std::str::from_utf8(&sizes)?.lines() {
        bytes = bytes
            .checked_add(size.parse::<u64>()?)
            .context("rebase input is too large")?;
        if bytes > MAX_TREE_BYTES {
            return Err(MergeCandidateError::Limit.into());
        }
        lines += 1;
    }
    ensure!(lines == count, "incomplete rebase object sizes");
    Ok(())
}

pub(crate) async fn bounded_read(
    git: &ReadRepository,
    args: &[&str],
    limit: u64,
) -> Result<(ExitStatus, Vec<u8>)> {
    run_bounded(git.spawn_read(args)?, limit, None).await
}

async fn run_git(
    mut child: GitProcess,
    directory: &Arc<TempDir>,
    limit: u64,
    input: Option<&[u8]>,
) -> Result<(ExitStatus, Vec<u8>)> {
    child.hold_candidate_scratch(Arc::clone(directory));
    run_bounded(child, limit, input).await
}

pub(crate) async fn run_bounded(
    mut child: GitProcess,
    limit: u64,
    input: Option<&[u8]>,
) -> Result<(ExitStatus, Vec<u8>)> {
    let result = timeout(COMMAND_DEADLINE, async {
        let mut stdout = child
            .take_stdout()
            .context("Git command output unavailable")?;
        let mut bytes = Vec::new();
        let mut read = (&mut stdout).take(limit + 1);
        if let Some(input) = input {
            let mut stdin = child
                .take_stdin()
                .context("Git command input unavailable")?;
            tokio::try_join!(
                async move { stdin.write_all(input).await },
                read.read_to_end(&mut bytes),
            )?;
        } else {
            read.read_to_end(&mut bytes).await?;
        }
        if bytes.len() as u64 > limit {
            return Err(MergeCandidateError::Limit.into());
        }
        Ok((child.wait().await?, bytes))
    })
    .await;
    if !matches!(&result, Ok(Ok(_))) {
        let _ = child.terminate_and_wait().await;
    }
    result.context("Git merge command timed out")?
}

async fn stage_pack(
    git: &ReadRepository,
    inspection: &ReadRepository,
    scratch: &Scratch<'_>,
    quarantine: &TempDir,
    result: &str,
    inputs: &[&str],
) -> Result<Option<String>> {
    // Pack only objects not already reachable through the pinned inputs.
    let mut revs = format!("{result}\n");
    for input in inputs {
        revs.push('^');
        revs.push_str(input);
        revs.push('\n');
    }
    let mut export = scratch.command(true);
    export
        .args([
            "pack-objects",
            "--stdout",
            "--revs",
            "--no-reuse-delta",
            "--threads=1",
            "--quiet",
            "--non-empty",
        ])
        .stdin(Stdio::piped());
    let mut export = git.spawn(export)?;
    export.hold_candidate_scratch(Arc::clone(&scratch.directory));
    let mut import = None;
    let staged = timeout(PACK_DEADLINE, async {
        let mut revisions = export
            .take_stdin()
            .context("could not send merge pack revisions")?;
        revisions.write_all(revs.as_bytes()).await?;
        drop(revisions);
        let mut source = export
            .take_stdout()
            .context("merge pack output unavailable")?;
        let mut first = [0_u8; 1];
        if source.read(&mut first).await? == 0 {
            ensure!(
                export.wait().await?.success(),
                "could not export merge objects"
            );
            return Ok(None);
        }
        let mut header = [0_u8; 12];
        header[0] = first[0];
        source.read_exact(&mut header[1..]).await?;
        ensure!(header[..4] == *b"PACK", "invalid merge object pack");
        let count = u32::from_be_bytes(
            header[8..12]
                .try_into()
                .expect("pack entry count has four bytes"),
        );
        if count > MAX_PACK_OBJECTS {
            return Err(MergeCandidateError::Limit.into());
        }

        let mut index = scratch.command(true);
        index
            .env("GIT_OBJECT_DIRECTORY", quarantine.path())
            .arg("index-pack")
            .args(["--stdin", "--strict", "--threads=1"])
            .arg(format!("--max-input-size={MAX_PACK_BYTES}"))
            .stdin(Stdio::piped());
        let worker = import.insert(inspection.spawn(index)?);
        let mut sink = worker
            .take_stdin()
            .context("merge pack input unavailable")?;
        sink.write_all(&header).await?;
        if tokio::io::copy(&mut source.take(MAX_PACK_BYTES - 11), &mut sink).await?
            > MAX_PACK_BYTES - 12
        {
            return Err(MergeCandidateError::Limit.into());
        }
        drop(sink);
        let mut output = Vec::new();
        worker
            .take_stdout()
            .context("merge pack index output unavailable")?
            .take(1025)
            .read_to_end(&mut output)
            .await?;
        ensure!(
            output.len() <= 1024
                && worker.wait().await?.success()
                && export.wait().await?.success(),
            "could not verify the merge pack"
        );
        let name = std::str::from_utf8(&output)?
            .trim_end()
            .strip_prefix("pack\t")
            .context("invalid merge pack index result")?;
        ensure!(
            valid_object_id(name) && name.len() == result.len(),
            "invalid staged pack identity"
        );
        Ok(Some(name.to_owned()))
    })
    .await;
    if !matches!(&staged, Ok(Ok(_))) {
        let _ = export.terminate_and_wait().await;
        if let Some(import) = &mut import {
            let _ = import.terminate_and_wait().await;
        }
    }
    staged.context("merge pack transfer timed out")?
}

struct PackKeep {
    path: PathBuf,
    file: fs::File,
}

impl Drop for PackKeep {
    fn drop(&mut self) {
        use std::os::unix::fs::MetadataExt;
        let owned = self
            .file
            .metadata()
            .ok()
            .zip(fs::symlink_metadata(&self.path).ok());
        if owned.is_some_and(|(file, path)| file.dev() == path.dev() && file.ino() == path.ino()) {
            let _ = fs::remove_file(&self.path);
        }
    }
}

fn promote_pack(objects: &Path, staged: &Path, hash: &str) -> Result<PackKeep> {
    let directory = objects.join("pack");
    create_private_dir(&directory)?;
    let path = directory.join(format!("pack-{hash}.keep"));
    let file = nofollow_options()
        .write(true)
        .create_new(true)
        .open(&path)?;
    let mut keep = PackKeep { path, file };
    writeln!(keep.file, "forged pull request candidate")?;
    keep.file.sync_all()?;
    fs::File::open(&directory)?.sync_all()?;
    for extension in ["pack", "idx"] {
        let name = format!("pack-{hash}.{extension}");
        let from = staged.join(&name);
        let to = directory.join(&name);
        let source = nofollow_options().read(true).open(&from)?;
        ensure!(source.metadata()?.is_file(), "invalid staged merge pack");
        source.sync_all()?;
        match fs::hard_link(from, &to) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
                let target = fs::symlink_metadata(&to)?;
                ensure!(
                    target.is_file() && target.len() == source.metadata()?.len(),
                    "merge pack destination is occupied"
                );
            }
            Err(error) => return Err(error).context("install staged merge pack"),
        }
    }
    fs::File::open(&directory)?.sync_all()?;
    fs::File::open(objects)?.sync_all()?;
    for extension in ["pack", "idx"] {
        // The live links are durable. Do not count each staged link again
        // while repository storage accounting observes this publication.
        let _ = fs::remove_file(staged.join(format!("pack-{hash}.{extension}")));
    }
    Ok(keep)
}
