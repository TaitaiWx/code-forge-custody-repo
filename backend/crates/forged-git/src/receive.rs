use crate::read_process::{command_for_path, lock_git_shared, policy_turn, wait_for_turn};
use crate::{GitProcess, PackTransport, ReadRepository, nofollow_options};
use anyhow::{Context, Result, ensure};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::os::unix::net::{SocketAddr, UnixListener};
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, LazyLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::{Builder, TempDir};
use tokio::sync::OnceCell;

const PRE_RECEIVE: &str = "#!/bin/sh\nexec \"$FORGED_REF_EXECUTABLE\" git-check-receive\n";
const REFERENCE_TRANSACTION: &str = r#"#!/bin/sh
case "$1" in prepared|committed|aborted) ;; *) exit 0 ;; esac
if [ "$1" = prepared ] && [ -n "${FORGED_LITERAL_REF:-}" ]; then
    # Git's no-deref old-OID check can still read a symbolic ref's target.
    # Verify the literal ref while the native publication holds its lock.
    status=0
    git symbolic-ref --quiet "$FORGED_LITERAL_REF" >/dev/null || status=$?
    [ "$status" -eq 1 ] || exit 1
fi
exec "$FORGED_REF_EXECUTABLE" git-record-ref-transaction "$@"
"#;

#[derive(Clone)]
pub struct ReceiveChannel(Arc<TempDir>);

impl ReceiveChannel {
    pub fn new() -> Result<Self> {
        let create = |base: &Path| {
            Builder::new()
                .prefix("fg-")
                .permissions(Permissions::from_mode(0o700))
                .tempdir_in(base)
        };
        let mut directory = create(&std::path::absolute(std::env::temp_dir())?)?;
        if SocketAddr::from_pathname(directory.path().join("0".repeat(32))).is_err() {
            directory = create(Path::new("/tmp"))?;
        }
        let channel = Self(Arc::new(directory));
        channel.probe()?;
        Ok(channel)
    }

    fn bind(&self) -> Result<(UnixListener, tempfile::TempPath, String)> {
        let directory = self.0.path();
        let stat = fs::symlink_metadata(directory)?;
        ensure!(
            stat.is_dir()
                && stat.mode() & 0o777 == 0o700
                && stat.uid() == unsafe { libc::geteuid() },
            "invalid push policy directory"
        );
        let mut bytes = [0; 16];
        getrandom::fill(&mut bytes)
            .map_err(|_| anyhow::anyhow!("could not generate Git receive identifier"))?;
        let id = hex::encode(bytes);
        let address = directory.join(&id);
        let listener = UnixListener::bind(&address)?;
        let socket = tempfile::TempPath::try_from_path(address)?;
        listener.set_nonblocking(true)?;
        Ok((listener, socket, id))
    }

    pub fn probe(&self) -> Result<()> {
        self.bind().map(drop)
    }
}

#[test]
fn policy_channel_probes_do_not_disrupt_active_pushes() -> Result<()> {
    let channel = ReceiveChannel::new()?;
    let directory = channel.0.path();
    let (listener, path, _) = channel.bind()?;
    channel.probe()?;
    assert!(path.exists());
    assert_eq!(fs::read_dir(directory)?.count(), 1);
    fs::set_permissions(directory, Permissions::from_mode(0o755))?;
    assert!(channel.probe().is_err());
    fs::set_permissions(directory, Permissions::from_mode(0o700))?;
    drop((listener, path));
    channel.probe()?;
    assert_eq!(fs::read_dir(directory)?.count(), 0);
    Ok(())
}

pub struct ReceiveEnvironment<'a> {
    pub channel: &'a ReceiveChannel,
    pub executable: &'a Path,
    pub journal_dir: &'a Path,
    pub repo_id: i64,
    pub pusher: &'a str,
    pub pusher_id: i64,
}

#[derive(Clone, Copy)]
pub struct SshReceiveCredential<'a> {
    pub fingerprint: &'a str,
    pub validity: Option<SshCertificateValidity>,
}

impl SshReceiveCredential<'_> {
    pub fn is_current(self) -> bool {
        self.validity.is_none_or(SshCertificateValidity::is_current)
    }
}

#[derive(Clone, Copy)]
pub struct SshCertificateValidity {
    pub valid_after: u64,
    pub valid_before: u64,
}

impl SshCertificateValidity {
    pub fn is_current(self) -> bool {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .is_ok_and(|now| self.valid_after <= now.as_secs() && now.as_secs() < self.valid_before)
    }
}

/// Hold the queue lock before opening the repository location, matching the
/// lock order used by transfers and repository settings.
pub struct RepositoryReceiveQueueLock {
    root: PathBuf,
    repo_id: i64,
    _lock: File,
    _turn: tokio::sync::OwnedRwLockReadGuard<()>,
}

pub struct PushAdmission {
    queue: RepositoryReceiveQueueLock,
    _slot: tokio::sync::SemaphorePermit<'static>,
}

pub struct RepositoryReceivePolicyLock {
    handler: tokio::task::JoinSet<()>,
    _approval: Option<File>,
    admission: PushAdmission,
}

pub async fn lock_repository_receive_policy(
    root: &Path,
    repo_id: i64,
    timeout: Duration,
) -> Result<RepositoryReceiveQueueLock> {
    let turn = policy_turn(root, repo_id);
    let (turn, timeout) = if timeout.is_zero() {
        (
            turn.try_read_owned()
                .map_err(|_| io::Error::from(io::ErrorKind::WouldBlock))?,
            timeout,
        )
    } else {
        wait_for_turn(timeout, turn.read_owned()).await?
    };
    let (root, lock) = lock_git_shared(root, ".forged-merge-queue", repo_id, timeout)
        .await
        .context("lock Git repository push policy")?;
    Ok(RepositoryReceiveQueueLock {
        root,
        repo_id,
        _lock: lock,
        _turn: turn,
    })
}

pub async fn lock_repository_approval_policy(
    root: &Path,
    root_org_id: i64,
    timeout: Duration,
) -> Result<File> {
    Ok(
        lock_git_shared(root, ".forged-org-approvals", root_org_id, timeout)
            .await
            .context("lock organization approval policy")?
            .1,
    )
}

pub async fn lock_organization_approval_edit(
    root: &Path,
    root_org_id: i64,
    timeout: Duration,
) -> Result<File> {
    Ok(crate::read_process::lock_git(
        root,
        ".forged-org-approvals",
        root_org_id,
        timeout,
        fs2::FileExt::try_lock_exclusive,
    )
    .await
    .context("lock organization policy for editing")?
    .1)
}

impl PushAdmission {
    pub async fn acquire(root: &Path, repo_id: i64, timeout: Duration) -> Result<Self> {
        let config = crate::limits::packing()?;
        Self::within_budget(root, repo_id, timeout, &config.receives, config.wait).await
    }

    async fn within_budget(
        root: &Path,
        repo_id: i64,
        timeout: Duration,
        budget: &'static crate::limits::Budget,
        wait: Duration,
    ) -> Result<Self> {
        let _admission = budget.track_admission();
        tokio::time::timeout(
            wait,
            Self::acquire_policy(root, repo_id, timeout, &budget.slots),
        )
        .await
        .context(crate::PackQueueFull)?
    }

    async fn acquire_policy(
        root: &Path,
        repo_id: i64,
        timeout: Duration,
        slots: &'static tokio::sync::Semaphore,
    ) -> Result<Self> {
        static PUSHES: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);
        let start = tokio::time::Instant::now();
        loop {
            let slot = crate::read_process::acquire_transfer(&PUSHES, slots).await?;
            match lock_repository_receive_policy(root, repo_id, Duration::ZERO).await {
                Ok(queue) => return Ok(Self { queue, _slot: slot }),
                Err(error)
                    if error
                        .downcast_ref::<io::Error>()
                        .is_some_and(|e| e.kind() == io::ErrorKind::WouldBlock) =>
                {
                    drop(slot)
                }
                Err(error) => return Err(error),
            }
            let queue = lock_repository_receive_policy(
                root,
                repo_id,
                timeout.saturating_sub(start.elapsed()),
            )
            .await?;
            if let Ok(slot) = slots.try_acquire() {
                return Ok(Self { queue, _slot: slot });
            }
        }
    }

    /// Take the organization lock after opening the repository location and
    /// resolving the repository's current approval root.
    pub async fn lock_approvals(
        self,
        approval_root_id: Option<i64>,
        timeout: Duration,
    ) -> Result<RepositoryReceivePolicyLock> {
        let approval = match approval_root_id {
            Some(id) => Some(lock_repository_approval_policy(&self.queue.root, id, timeout).await?),
            None => None,
        };
        Ok(RepositoryReceivePolicyLock {
            handler: tokio::task::JoinSet::new(),
            _approval: approval,
            admission: self,
        })
    }
}

#[tokio::test]
async fn queued_merge_precedes_new_pushes_without_blocking_other_repositories() -> Result<()> {
    let root = tempfile::tempdir()?;
    let root = root.path();
    let budget = Duration::from_secs(5);
    let active = lock_repository_receive_policy(root, 1, budget).await?;
    let merge = crate::lock_repository_merge_queue(root, 1, budget);
    tokio::pin!(merge);
    tokio::select! {
        biased;
        _ = &mut merge => anyhow::bail!("merge bypassed push"),
        _ = std::future::ready(()) => {}
    }
    let other = lock_repository_receive_policy(root, 2, Duration::ZERO).await?;
    assert!(
        lock_repository_receive_policy(root, 1, Duration::ZERO)
            .await
            .is_err()
    );
    drop(active);
    let writer = merge.await?;
    assert!(
        lock_repository_receive_policy(root, 1, Duration::ZERO)
            .await
            .is_err()
    );
    drop((writer, other));
    let _reader = lock_repository_receive_policy(root, 1, budget).await?;
    Ok(())
}

#[tokio::test]
async fn push_admission_queues_before_policy_and_returns_capacity() -> Result<()> {
    let root = tempfile::tempdir()?;
    let budget = &crate::limits::packing()?.receives;
    let slots = &budget.slots;
    let before = budget.stats();
    let capacity = slots.available_permits();
    let held = slots.try_acquire_many(capacity as u32)?;
    let acquire = |repo| PushAdmission::acquire(root.path(), repo, Duration::ZERO);
    tokio::select! {
        biased;
        _ = acquire(1) => anyhow::bail!("push bypassed admission"),
        _ = std::future::ready(()) => {}
    }
    assert_eq!(budget.stats().waiting, before.waiting);
    assert_eq!(budget.stats().attempts, before.attempts + 1);
    assert!(!root.path().join(".forged-merge-queue").exists());
    drop(held);
    assert!(acquire(0).await.is_err());
    assert_eq!(slots.available_permits(), capacity);
    let policy = acquire(1)
        .await?
        .lock_approvals(None, Duration::ZERO)
        .await?;
    assert_eq!(slots.available_permits(), capacity - 1);
    assert!(
        crate::lock_repository_merge_queue(root.path(), 1, Duration::ZERO)
            .await
            .is_err()
    );
    drop(policy);
    assert_eq!(slots.available_permits(), capacity);
    let exclusive =
        crate::lock_repository_merge_queue(root.path(), 1, Duration::from_secs(5)).await?;
    let expired = tokio::time::timeout(
        Duration::from_secs(1),
        PushAdmission::within_budget(
            root.path(),
            1,
            Duration::from_secs(5),
            budget,
            Duration::from_millis(30),
        ),
    )
    .await?;
    assert!(expired.is_err_and(|e| e.is::<crate::PackQueueFull>()));
    assert_eq!(budget.stats().waiting, before.waiting);
    assert_eq!(slots.available_permits(), capacity);
    let waiting = PushAdmission::acquire(root.path(), 1, Duration::from_secs(5));
    tokio::pin!(waiting);
    tokio::select! {
        biased;
        _ = &mut waiting => anyhow::bail!("push bypassed policy"),
        _ = std::future::ready(()) => {}
    }
    assert_eq!(slots.available_permits(), capacity);
    assert_eq!(budget.stats().waiting, before.waiting + 1);
    drop(acquire(2).await?);
    drop(exclusive);
    drop(waiting.await?);
    assert_eq!(budget.stats().waiting, before.waiting);
    assert_eq!(slots.available_permits(), capacity);
    Ok(())
}

#[tokio::test]
async fn concurrent_publications_share_only_live_private_hooks() -> Result<()> {
    let root = tempfile::tempdir()?;
    let (first, second) = tokio::try_join!(receive_hooks(root.path()), receive_hooks(root.path()))?;
    let path = first.path().to_owned();
    assert_eq!(second.path(), path);
    drop(first);
    let later = receive_hooks(root.path()).await?;
    assert_eq!(later.path(), path);
    drop(later);
    let other_root = tempfile::tempdir()?;
    let other = receive_hooks(other_root.path()).await?;
    assert_ne!(path, other.path());
    let script = path.join("reference-transaction");
    assert_eq!(fs::read_to_string(&script)?, REFERENCE_TRANSACTION);
    let extra = path.join("update");
    fs::write(&extra, b"")?;
    assert!(receive_hooks(root.path()).await.is_err());
    fs::remove_file(extra)?;
    fs::set_permissions(&script, Permissions::from_mode(0o600))?;
    assert!(receive_hooks(root.path()).await.is_err());
    drop(second);
    assert!(!path.exists());
    assert!(other.path().exists());
    Ok(())
}

impl ReadRepository {
    pub async fn advertise_receive_pack(&self) -> Result<GitProcess> {
        let mut command = command_for_path(&self.path);
        command
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "receive-pack",
                "--stateless-rpc",
                "--advertise-refs",
            ])
            .arg(&self.path);
        crate::read_process::launch_transfer(|| self.spawn(command)).await
    }

    pub async fn check_receive_hooks(&self) -> Result<()> {
        let mut config = command_for_path(&self.path);
        config.args([
            "config",
            "--includes",
            "--null",
            "--get-regexp",
            r"^(core\.hookspath|receive\.procreceiverefs|hook\..*)$",
        ]);
        let (status, output) = crate::read_process::launch_transfer(|| self.spawn(config))
            .await?
            .capture_stdout()
            .await?;
        ensure!(
            status.success() || status.code() == Some(1) && output.is_empty(),
            "could not inspect repository Git hook configuration"
        );
        check_hook_config(&self.path, &output)?;

        let directory = self.path.join("hooks");
        tokio::task::spawn_blocking(move || check_repository_hooks(&directory)).await?
    }

    pub(crate) async fn prepare_receive_hooks(&self) -> Result<ReceiveHooks> {
        self.check_receive_hooks().await?;
        receive_hooks(&self.root).await
    }

    pub async fn spawn_receive_pack<F>(
        &self,
        environment: &ReceiveEnvironment<'_>,
        mut policy: RepositoryReceivePolicyLock,
        transport: PackTransport,
        handle: impl FnOnce(tokio::net::UnixStream, PathBuf) -> F + Send + 'static,
    ) -> Result<GitProcess>
    where
        F: Future<Output = ()> + Send + 'static,
    {
        ensure!(
            self.id == environment.repo_id
                && self.id == policy.admission.queue.repo_id
                && self.root == policy.admission.queue.root,
            "push policy belongs to a different Git repository"
        );
        ensure!(
            environment.pusher_id > 0 && !environment.pusher.is_empty(),
            "missing Git pusher identity"
        );
        ensure!(
            environment.executable.is_absolute(),
            "Git receive executable must be an absolute path"
        );

        let hooks = self.prepare_receive_hooks().await?;
        let (listener, socket, receive_id) = environment.channel.bind()?;
        let address = socket.to_path_buf();
        let listener = tokio::net::UnixListener::from_std(listener)?;
        let path = self.path.clone();
        policy.handler.spawn(async move {
            let peer = listener.accept().await;
            drop(listener);
            drop(socket);
            if let Ok((peer, _)) = peer {
                handle(peer, path).await;
            }
        });

        let mut hooks_config = OsString::from("core.hooksPath=");
        hooks_config.push(hooks.path());
        let mut command = command_for_path(&self.path);
        command.arg("-c").arg(hooks_config).args([
            "-c",
            "hook.pre-receive.enabled=true",
            "-c",
            "hook.reference-transaction.enabled=true",
            "-c",
            "gc.autoDetach=false",
            "-c",
            "maintenance.autoDetach=false",
            "-c",
            &crate::limits::packing()?.unpack_limit,
            "receive-pack",
        ]);
        match transport {
            PackTransport::Http => command.arg("--stateless-rpc"),
            PackTransport::Ssh => command.stderr(Stdio::piped()),
        };
        command
            .arg(&self.path)
            .stdin(Stdio::piped())
            .env("FORGED_RECEIVE_SOCKET", address)
            .env("FORGED_REPO_ID", environment.repo_id.to_string())
            .env("FORGED_REPO_PATH", &self.path)
            .env("FORGED_PUSHER", environment.pusher)
            .env("FORGED_REF_EXECUTABLE", environment.executable)
            .env(
                "FORGED_REF_JOURNAL",
                std::path::absolute(environment.journal_dir)?,
            )
            .env("FORGED_PUSH_RECEIVE_ID", receive_id);
        let mut process = crate::read_process::launch_transfer(|| self.spawn(command)).await?;
        process.hold_receive_resources(hooks, policy);
        Ok(process)
    }
}

fn check_hook_config(repo: &Path, records: &[u8]) -> Result<()> {
    let default = repo.join("hooks");
    for record in records
        .split(|byte| *byte == 0)
        .filter(|item| !item.is_empty())
    {
        // `git config --null --get-regexp` delimits keys and values with LF.
        let supported = record
            .strip_prefix(b"core.hookspath\n")
            .is_some_and(|value| {
                matches!(value, b"hooks" | b"./hooks" | b"/dev/null")
                    || Path::new(OsStr::from_bytes(value)) == default
            });
        ensure!(supported, "unsupported repository Git hook configuration");
    }
    Ok(())
}

fn check_repository_hooks(directory: &Path) -> Result<()> {
    match fs::symlink_metadata(directory) {
        Ok(metadata) => ensure!(metadata.is_dir(), "invalid repository Git hooks directory"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).context("inspect repository Git hooks directory"),
    }

    for name in [
        "pre-receive",
        "reference-transaction",
        "update",
        "proc-receive",
        "post-receive",
        "post-update",
        "push-to-checkout",
        "post-index-change",
        "pre-auto-gc",
    ] {
        let path = directory.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("inspect Git hook {name}")),
        };
        ensure!(
            metadata.is_file() && metadata.permissions().mode() & 0o111 == 0,
            "unsupported repository Git hook {name}"
        );
    }
    Ok(())
}

pub struct ReceiveHooks(Arc<OnceCell<TempDir>>);

impl ReceiveHooks {
    pub(crate) fn path(&self) -> &Path {
        self.0.get().expect("initialized Git receive hooks").path()
    }
}

pub async fn receive_hooks(root: &Path) -> Result<ReceiveHooks> {
    type Groups = forged_concurrency::Batches<PathBuf, OnceCell<TempDir>>;
    static GROUPS: LazyLock<Groups> = LazyLock::new(Groups::default);
    let hooks = ReceiveHooks(GROUPS.join(root.to_owned()));
    hooks
        .0
        .get_or_try_init(|| {
            let root = root.to_owned();
            async move { tokio::task::spawn_blocking(move || create_receive_hooks(&root)).await? }
        })
        .await?;
    tokio::task::spawn_blocking(move || {
        let dir = fs::symlink_metadata(hooks.path())?;
        ensure!(
            dir.is_dir() && dir.permissions().mode() & 0o777 == 0o700,
            "invalid Git hook directory"
        );
        ensure!(
            fs::read_dir(hooks.path())?.nth(HOOKS.len()).is_none(),
            "unexpected Git hook"
        );
        for (name, script) in HOOKS {
            let path = hooks.path().join(name);
            let file = crate::journal::journal_open_options()
                .read(true)
                .open(&path)?;
            let metadata = file.metadata()?;
            let mut contents = Vec::with_capacity(script.len());
            ensure!(
                metadata.is_file()
                    && metadata.permissions().mode() & 0o777 == 0o500
                    && metadata.len() == script.len() as u64
                    && file
                        .take(script.len() as u64 + 1)
                        .read_to_end(&mut contents)?
                        == script.len()
                    && contents == script.as_bytes(),
                "invalid Git hook {name}"
            );
            let path = CString::new(path.as_os_str().as_bytes())?;
            if unsafe { libc::access(path.as_ptr(), libc::X_OK) } != 0 {
                return Err(io::Error::last_os_error())
                    .with_context(|| format!("execute Git hook {name}"));
            }
        }
        Ok(hooks)
    })
    .await?
}

const HOOKS: [(&str, &str); 2] = [
    ("pre-receive", PRE_RECEIVE),
    ("reference-transaction", REFERENCE_TRANSACTION),
];

fn create_receive_hooks(root: &Path) -> Result<TempDir> {
    let hooks = Builder::new()
        .prefix(".forged-receive-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(root)
        .context("create private Git receive hooks directory")?;
    for (name, script) in HOOKS {
        let path = hooks.path().join(name);
        let mut file = nofollow_options()
            .create_new(true)
            .write(true)
            .open(&path)?;
        file.write_all(script.as_bytes())?;
        file.set_permissions(Permissions::from_mode(0o500))?;
    }
    Ok(hooks)
}
