use std::{
    fs::{self, File, OpenOptions},
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    process::Stdio,
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use tempfile::{Builder, TempDir};
use tokio::{
    io::AsyncWriteExt,
    sync::{Semaphore, SemaphorePermit},
    time::timeout,
};

use crate::{
    GitProcess, ReadRepository,
    compare::{stored_branch_ref, valid_branch_name},
    journal::{valid_object_id, zero_oid},
    ref_publication::PublicationError,
    secret_scan::git_push_command,
};

const SNAPSHOT_TIMEOUT: Duration = Duration::from_secs(30);
const VERIFY_TIMEOUT: Duration = Duration::from_secs(5);
const MAX_PACK_BYTES: &str = "2147483648";
static IMPORT_SLOTS: Semaphore = Semaphore::const_new(2);

pub struct ForkSnapshot {
    target: PathBuf,
    source: PathBuf,
    branch: String,
    head: String,
    target_tip: String,
    reference: String,
    quarantine: Option<Arc<TempDir>>,
    _slot: SemaphorePermit<'static>,
}

impl ForkSnapshot {
    pub fn head(&self) -> &str {
        &self.head
    }

    pub fn reference(&self) -> &str {
        &self.reference
    }

    pub fn quarantine(&self) -> Option<&Path> {
        self.quarantine.as_ref().map(|directory| directory.path())
    }

    /// Inspect staged source objects alongside the target's live objects before publication.
    pub fn inspection_view(&self, target: &ReadRepository) -> Result<Option<ReadRepository>> {
        ensure!(
            self.target == target.path,
            "fork snapshot belongs to a different repository"
        );
        target.require_live_objects()?;
        Ok(self
            .quarantine
            .as_ref()
            .map(|directory| target.inspect_candidate(Arc::clone(directory))))
    }

    /// Add one immutable ref while preventing the source branch from advancing.
    /// The application retains its authorization transaction until this returns.
    pub async fn publish(
        &self,
        target: &ReadRepository,
        source: &ReadRepository,
        target_branch: &str,
    ) -> Result<()> {
        ensure!(
            self.target == target.path && self.source == source.path,
            "fork snapshot belongs to a different repository"
        );
        let target_ref = stored_branch_ref(target_branch).context("invalid target branch")?;
        target.require_live_objects()?;
        let verify = verify_fork_branch(source, &self.branch, &self.head).await?;

        ensure!(
            target
                .resolve_stored_branch_commit(target_branch)
                .await?
                .as_deref()
                == Some(self.target_tip.as_str()),
            "target branch changed before snapshot publication"
        );

        let keep = match &self.quarantine {
            Some(quarantine) => {
                let incoming = quarantine.path().to_owned();
                let objects = target.path.join("objects");
                Some(
                    tokio::task::spawn_blocking(move || install_pack(&incoming, &objects))
                        .await??,
                )
            }
            None => None,
        };
        let mut publish = target.spawn_read_with_input(&["update-ref", "--no-deref", "--stdin"])?;
        publish.hold_source_verification(verify);
        let result = timeout(VERIFY_TIMEOUT, async {
            let mut stdin = publish
                .take_stdin()
                .context("Git snapshot publication input missing")?;
            stdin
                .write_all(format!("start\noption no-deref\nverify {target_ref} {}\noption no-deref\ncreate {} {}\nprepare\ncommit\n", self.target_tip, self.reference, self.head).as_bytes())
                .await?;
            drop(stdin);
            ensure!(
                publish.wait().await?.success(),
                "could not create immutable fork snapshot"
            );
            Ok::<_, anyhow::Error>(())
        })
        .await;
        if !matches!(result, Ok(Ok(()))) {
            let _ = publish.terminate_and_wait().await;
        }
        drop(keep);
        result.context("fork snapshot publication timed out")?
    }
}

/// A prepared verify-only transaction keeps the original fork branch locked
/// until the returned process is dropped.
pub(crate) async fn verify_fork_branch(
    source: &ReadRepository,
    branch: &str,
    head: &str,
) -> Result<GitProcess> {
    source.require_live_objects()?;
    ensure!(valid_branch_name(branch), "invalid fork source branch");
    ensure!(
        valid_object_id(head) && !zero_oid(head),
        "invalid fork source revision"
    );
    let reference = format!("refs/heads/{branch}");
    if timeout(VERIFY_TIMEOUT, source.direct_ref_object_id(&reference))
        .await
        .context("fork source lookup timed out")??
        .as_deref()
        != Some(head)
    {
        return Err(PublicationError::RefChanged.into());
    }
    verify_refs(source.spawn_ref_transaction()?, &[(&reference, head)]).await
}

#[must_use]
pub struct PullRequestVerification<'a> {
    repository: &'a ReadRepository,
    verifier: GitProcess,
    reader: Option<GitProcess>,
    head: String,
    base: String,
    tips: &'a [String; 2],
}

impl ReadRepository {
    pub async fn begin_pull_request_verification<'a>(
        &'a self,
        source: &str,
        target: &str,
        tips: &'a [String; 2],
    ) -> Result<PullRequestVerification<'a>> {
        self.require_live_objects()?;
        let head = stored_branch_ref(source).context("invalid source branch")?;
        let base = stored_branch_ref(target).context("invalid target branch")?;
        ensure!(head != base, "identical branches");
        let (verifier, reader) = crate::read_process::launch(|| {
            Ok((self.spawn_ref_transaction()?, self.start_ref_reader()?))
        })
        .await?;
        Ok(PullRequestVerification {
            repository: self,
            verifier,
            reader,
            head,
            base,
            tips,
        })
    }
}

impl PullRequestVerification<'_> {
    pub async fn pin(self) -> Result<GitProcess> {
        let pins = verify_refs(
            self.verifier,
            &[(&self.head, &self.tips[0]), (&self.base, &self.tips[1])],
        )
        .await?;
        if self
            .repository
            .read_ref_tips(&self.head, &self.base, self.reader)
            .await?
            .as_ref()
            != Some(self.tips)
        {
            return Err(PublicationError::RefChanged.into());
        }
        Ok(pins)
    }
}

async fn verify_refs(mut verify: GitProcess, refs: &[(&str, &str)]) -> Result<GitProcess> {
    let mut commands = String::from("start\n");
    for (reference, sha) in refs {
        ensure!(
            valid_object_id(sha) && !zero_oid(sha),
            "invalid pinned object"
        );
        commands.push_str(&format!("option no-deref\nverify {reference} {sha}\n"));
    }
    commands.push_str("prepare\n");
    if !timeout(VERIFY_TIMEOUT, verify.prepare_ref_transaction(&commands))
        .await
        .context("Git reference verification timed out")??
    {
        return Err(PublicationError::RefChanged.into());
    }
    Ok(verify)
}

impl ReadRepository {
    /// Stage a commit obtained from another verified bare repository on this
    /// storage volume. No reference or reachable target object is changed.
    pub async fn stage_fork_snapshot(
        &self,
        source: &ReadRepository,
        branch: &str,
        target_tip: &str,
    ) -> Result<ForkSnapshot> {
        ensure!(
            self.id != source.id && self.root == source.root && valid_branch_name(branch),
            "invalid fork source repository or branch"
        );
        ensure!(
            valid_object_id(target_tip),
            "invalid target branch revision"
        );
        self.check_receive_hooks().await?;
        let slot = IMPORT_SLOTS
            .try_acquire()
            .context("fork snapshot capacity in use")?;
        let mut nonce = [0u8; 16];
        getrandom::fill(&mut nonce)
            .map_err(|_| anyhow::anyhow!("allocate fork snapshot identifier"))?;
        let reference = format!(
            "refs/forks/pr/{}/{}/{branch}",
            source.id,
            hex::encode(nonce)
        );
        ensure!(
            crate::fork_snapshot_branch(&reference, source.id) == Some(branch),
            "fork snapshot reference is too long"
        );
        timeout(SNAPSHOT_TIMEOUT, async {
            let head = source
                .resolve_branch_commit(branch)
                .await?
                .context("fork branch not found")?;
            ensure!(
                head.len() == target_tip.len(),
                "fork and target use different Git object formats"
            );
            let quarantine = if self.resolve_commit(&head).await?.as_deref() == Some(head.as_str())
            {
                None
            } else {
                let objects = self.path.join("objects");
                let incoming = tokio::task::spawn_blocking(move || -> Result<_> {
                    ensure!(
                        fs::symlink_metadata(&objects)?.is_dir(),
                        "invalid target object directory"
                    );
                    Ok(Builder::new()
                        .prefix("incoming-")
                        .rand_bytes(6)
                        .tempdir_in(objects)?)
                })
                .await??;
                import_pack(self, source, &head, target_tip, incoming.path()).await?;
                Some(incoming)
            };
            Ok(ForkSnapshot {
                target: self.path.clone(),
                source: source.path.clone(),
                branch: branch.into(),
                head,
                target_tip: target_tip.into(),
                reference,
                quarantine: quarantine.map(Arc::new),
                _slot: slot,
            })
        })
        .await
        .context("fork snapshot import timed out")?
    }
}

async fn import_pack(
    target: &ReadRepository,
    source: &ReadRepository,
    head: &str,
    target_tip: &str,
    quarantine: &Path,
) -> Result<()> {
    let common = source.resolve_commit(target_tip).await?.as_deref() == Some(target_tip);
    let mut pack = source.spawn_read_with_input(&[
        "pack-objects",
        "--stdout",
        "--revs",
        "--delta-base-offset",
    ])?;
    let mut encode = pack.take_stdin().context("Git source pack input missing")?;
    let mut stream = pack
        .take_stdout()
        .context("Git source pack output missing")?;

    let mut command =
        tokio::process::Command::from(git_push_command(&target.path, Some(quarantine))?);
    command
        .args([
            "-c",
            "core.hooksPath=/dev/null",
            "-c",
            "pack.writeReverseIndex=false",
            "index-pack",
            "--stdin",
            "--strict",
        ])
        .arg(format!("--max-input-size={MAX_PACK_BYTES}"))
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let mut index = target.spawn(command)?;
    let mut decode = index
        .take_stdin()
        .context("Git target pack input missing")?;

    let revisions = if common {
        format!("{head}\n^{target_tip}\n")
    } else {
        format!("{head}\n")
    };
    let (transfer, encoding, decoding, revision_input) = tokio::join!(
        async move {
            tokio::io::copy(&mut stream, &mut decode).await?;
            decode.shutdown().await
        },
        pack.wait(),
        index.wait(),
        async move {
            encode.write_all(revisions.as_bytes()).await?;
            encode.shutdown().await
        },
    );
    revision_input.context("write pinned fork revision")?;
    transfer.context("copy fork Git pack")?;
    ensure!(
        encoding?.success() && decoding?.success(),
        "could not stage bounded fork Git pack"
    );

    let mut command =
        tokio::process::Command::from(git_push_command(&target.path, Some(quarantine))?);
    command
        .args(["cat-file", "-t", head])
        .stdout(Stdio::piped())
        .kill_on_drop(true);
    #[cfg(unix)]
    command.process_group(0);
    let (status, kind) = target.spawn(command)?.capture_stdout().await?;
    ensure!(
        status.success() && kind == b"commit\n",
        "fork snapshot does not resolve to a commit"
    );
    Ok(())
}

struct PackKeep(Option<PathBuf>);

impl Drop for PackKeep {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() {
            let _ = fs::remove_file(path);
        }
    }
}

fn install_pack(quarantine: &Path, objects: &Path) -> Result<PackKeep> {
    let source = quarantine.join("pack");
    let mut pack = None;
    for entry in fs::read_dir(&source)? {
        let path = entry?.path();
        ensure!(
            !fs::symlink_metadata(&path)?.is_symlink(),
            "invalid staged Git pack file"
        );
        if path.extension().is_some_and(|ext| ext == "pack") {
            ensure!(
                pack.replace(path).is_none(),
                "unexpected multiple fork Git packs"
            );
        }
    }
    let pack = pack.context("staged fork Git pack is missing")?;
    let stem = pack
        .file_stem()
        .and_then(|name| name.to_str())
        .context("invalid staged Git pack name")?;
    ensure!(
        stem.strip_prefix("pack-").is_some_and(valid_object_id),
        "invalid staged Git pack name"
    );
    let destination = objects.join("pack");
    match fs::create_dir(&destination) {
        Ok(()) => File::open(objects)?.sync_all()?,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            ensure!(
                fs::symlink_metadata(&destination)?.is_dir(),
                "invalid target Git pack directory"
            );
        }
        Err(error) => return Err(error.into()),
    }
    let keep_path = destination.join(format!("{stem}.keep"));
    let keep = match OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&keep_path)
    {
        Ok(mut file) => {
            let guard = PackKeep(Some(keep_path));
            file.write_all(b"Forge fork snapshot publication\n")?;
            file.sync_all()?;
            guard
        }
        Err(error) if error.kind() == ErrorKind::AlreadyExists => PackKeep(None),
        Err(error) => return Err(error.into()),
    };
    for extension in ["pack", "idx"] {
        let from = source.join(format!("{stem}.{extension}"));
        let to = destination.join(format!("{stem}.{extension}"));
        let meta = fs::symlink_metadata(&from)?;
        ensure!(meta.is_file(), "invalid staged Git pack member");
        File::open(&from)?.sync_all()?;
        match fs::hard_link(&from, &to) {
            Ok(()) => {}
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                let installed = fs::symlink_metadata(&to)?;
                ensure!(
                    installed.is_file() && installed.len() == meta.len(),
                    "conflicting target Git pack"
                );
            }
            Err(error) => return Err(error.into()),
        }
    }
    File::open(destination)?.sync_all()?;
    Ok(keep)
}

#[tokio::test]
async fn pull_request_pins_only_the_reviewed_refs_and_rejects_stale_tips() -> Result<()> {
    crate::check_receive_git()?;
    use crate::{RepositoryLayout, lock_repository_for_read, provision_repository};
    let root = tempfile::tempdir()?;
    provision_repository(
        root.path().to_owned(),
        "team".into(),
        "review".into(),
        1,
        RepositoryLayout::Id,
    )
    .await
    .expect("provision repository")
    .complete(true)
    .await?;
    let lock = lock_repository_for_read(root.path(), 1, VERIFY_TIMEOUT).await?;
    let git = lock
        .open("team", "review")
        .await?
        .context("missing repository")?;
    let mut initial = git
        .prepare_initial_commit(
            &[("README", "Review")],
            "author",
            "author@example.test",
            "Initial",
        )
        .await?;
    initial.promote().await?;
    let tips = [initial.oid().to_owned(), initial.oid().to_owned()];
    for branch in ["refs/heads/source", "refs/heads/main"] {
        ensure!(
            git.read_output(&["update-ref", branch, initial.oid()])
                .await?
                .0
                .success(),
            "create branch"
        );
    }
    assert!(git.direct_ref_object_id("refs/heads/m*").await.is_err());
    for args in [
        &["pack-refs", "--all", "--prune"][..],
        &["symbolic-ref", "refs/heads/alias", "refs/heads/main"],
        &["symbolic-ref", "refs/heads/dangling", "refs/heads/absent"],
        &["update-ref", "refs/heads/topic/sub", initial.oid()],
    ] {
        assert!(git.read_output(args).await?.0.success());
    }
    for name in ["alias", "dangling", "topic", "absent"] {
        assert_eq!(git.resolve_branch_commit(name).await?, None);
        assert_eq!(git.branch_tips(name, "main").await?, None);
    }
    assert_eq!(
        git.resolve_branch_commit("main").await?,
        Some(tips[1].clone())
    );
    let verification = git
        .begin_pull_request_verification("source", "main", &tips)
        .await?;
    let guard = verification.pin().await?;
    let delete = async |name: &str| -> Result<bool> {
        Ok(git
            .read_output(&[
                "-c",
                "core.filesRefLockTimeout=0",
                "update-ref",
                "-d",
                name,
                initial.oid(),
            ])
            .await?
            .0
            .success())
    };
    assert!(!delete("refs/heads/main").await?);
    assert!(!delete("refs/heads/source").await?);
    assert!(
        git.read_output(&["update-ref", "refs/heads/other", initial.oid()])
            .await?
            .0
            .success()
    );
    drop(guard);
    let pending = git
        .begin_pull_request_verification("source", "main", &tips)
        .await?;
    timeout(VERIFY_TIMEOUT, async {
        while !delete("refs/heads/source").await? {
            tokio::task::yield_now().await;
        }
        Ok::<_, anyhow::Error>(())
    })
    .await??;
    assert!(pending.pin().await.is_err());
    let alias = git
        .begin_pull_request_verification("source", "main", &tips)
        .await?;
    assert!(
        git.read_output(&["symbolic-ref", "refs/heads/source", "refs/heads/main"])
            .await?
            .0
            .success()
    );
    assert!(alias.pin().await.is_err());
    assert_eq!(
        git.resolve_branch_commit("main").await?.as_deref(),
        Some(initial.oid())
    );
    Ok(())
}
