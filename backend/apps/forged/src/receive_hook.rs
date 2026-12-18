use std::{
    collections::HashSet,
    env,
    io::{self, Read, Write},
    os::unix::{ffi::OsStrExt, net::UnixStream},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use forged_git::{
    ReceiveUpdate, SshReceiveCredential, git_push_command, parse_received_updates,
    scan_push_secrets, selected_repository, validated_push_quarantine,
};
use forged_store::{PushRefPolicy, SecretProtectionMode, Store};

use crate::repository_storage::repository_bytes;
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const MAX_UPDATE_BYTES: u64 = 512 * 1024;
const HOOK_TIMEOUT: Duration = Duration::from_secs(60);

const MAX_PATH_BYTES: usize = 4096;

pub(crate) fn run() -> Result<()> {
    let (rejection, notice) = request().map_err(|_| anyhow::anyhow!("push policy unavailable"))?;
    if let Some(message) = notice {
        eprintln!("{message}");
    }
    if let Some(message) = rejection {
        bail!("{message}");
    }
    Ok(())
}

fn request() -> Result<(Option<String>, Option<String>)> {
    let repo = PathBuf::from(env::var_os("FORGED_REPO_PATH").context("missing repository")?);
    ensure!(
        repo.is_absolute() && repo == env::current_dir()?,
        "invalid repository"
    );
    let quarantine = env::var_os("GIT_QUARANTINE_PATH").unwrap_or_default();
    let mut data = quarantine.as_bytes().to_vec();
    ensure!(data.len() <= MAX_PATH_BYTES, "quarantine path too long");
    data.push(0);
    let header = data.len();
    io::stdin()
        .lock()
        .take(MAX_UPDATE_BYTES + 1)
        .read_to_end(&mut data)?;
    ensure!(
        data.len() - header <= MAX_UPDATE_BYTES as usize,
        "too many updates"
    );
    let mut peer = UnixStream::connect(
        env::var_os("FORGED_RECEIVE_SOCKET").context("missing policy channel")?,
    )?;
    peer.set_write_timeout(Some(HOOK_TIMEOUT))?;
    peer.set_read_timeout(Some(HOOK_TIMEOUT + Duration::from_secs(1)))?;
    peer.write_all(&u32::try_from(data.len())?.to_be_bytes())?;
    peer.write_all(&data)?;
    let mut response = Vec::new();
    peer.take(MAX_UPDATE_BYTES).read_to_end(&mut response)?;
    Ok(serde_json::from_slice(&response)?)
}

pub(crate) async fn serve(mut peer: tokio::net::UnixStream, context: PushContext<'_>) {
    let check = async {
        let size = peer.read_u32().await? as usize;
        ensure!(
            size <= MAX_PATH_BYTES + 1 + MAX_UPDATE_BYTES as usize,
            "invalid request length"
        );
        let mut data = vec![0; size];
        peer.read_exact(&mut data).await?;
        let (path, raw) = data.split_at(data.iter().position(|b| *b == 0).context("missing path")?);
        let raw = &raw[1..];
        ensure!(
            path.len() <= MAX_PATH_BYTES && raw.len() <= MAX_UPDATE_BYTES as usize,
            "invalid policy request"
        );
        let quarantine = validated_push_quarantine(
            context.path,
            Some(Path::new(std::ffi::OsStr::from_bytes(path))),
        )?;
        let updates = parse_received_updates(raw)?;
        ensure!(!updates.is_empty(), "empty push");
        let mut notice = None;
        let result = check(&context, &updates, quarantine.as_deref(), &mut notice).await?;
        peer.write_all(&serde_json::to_vec(&(result, notice))?)
            .await?;
        Ok::<_, anyhow::Error>(())
    };
    if !matches!(tokio::time::timeout(HOOK_TIMEOUT, check).await, Ok(Ok(()))) {
        eprintln!(
            "Git push policy unavailable for repository {}",
            context.repo_id
        );
    }
}

async fn check(
    context: &PushContext<'_>,
    updates: &[ReceiveUpdate],
    quarantine: Option<&Path>,
    notice: &mut Option<String>,
) -> Result<Option<String>> {
    let PushContext {
        store,
        repo_id,
        actor_id,
        ..
    } = *context;
    let result = check_policy(context, updates, quarantine, notice).await?;
    if result.is_some() {
        let logged = tokio::time::timeout(
            Duration::from_secs(2),
            store.record_rejected_push(repo_id, actor_id),
        )
        .await;
        if !matches!(logged, Ok(Ok(()))) {
            // Keep database diagnostics away from the Git client.
            eprintln!("Forge could not record rejected push");
        }
    }
    Ok(result)
}

pub(crate) struct PushContext<'a> {
    pub(crate) store: &'a Store,
    pub(crate) root: &'a Path,
    pub(crate) path: &'a Path,
    pub(crate) repo_id: i64,
    pub(crate) actor_id: i64,
    pub(crate) pusher: &'a str,
    pub(crate) ssh: Option<SshReceiveCredential<'a>>,
}

async fn check_policy(
    context: &PushContext<'_>,
    updates: &[ReceiveUpdate],
    quarantine: Option<&Path>,
    notice: &mut Option<String>,
) -> Result<Option<String>> {
    let PushContext {
        store,
        root,
        path,
        repo_id,
        actor_id,
        pusher,
        ssh,
    } = *context;
    if !ssh_key_current(store, ssh, actor_id).await? {
        return Ok(Some("SSH key no longer authorized".into()));
    }
    let repo = store
        .push_policy_repository(repo_id, actor_id)
        .await?
        .context("repository unavailable")?;
    if selected_repository(root, repo_id, &repo.namespace, &repo.name)?.path != path {
        return Ok(Some("repository moved; retry the push".into()));
    }
    if !repo.can_write || repo.is_archived || repo.username.as_deref() != Some(pusher) {
        return Ok(Some(
            "repository is no longer writable by this account".into(),
        ));
    }
    if repo.maintenance_message.is_some() {
        return Ok(Some("Forge is in maintenance mode".into()));
    }

    let advertised_default = if repo.approval_root().is_some() {
        tokio::fs::read_to_string(path.join("HEAD"))
            .await?
            .trim()
            .strip_prefix("ref: refs/heads/")
            .map(str::to_owned)
    } else {
        None
    };
    let mut tips = Vec::new();
    let mut seen = HashSet::new();
    let policies = store.check_push_refs(
        &repo,
        advertised_default.as_deref(),
        updates.iter().map(|update| {
            (
                update.name.as_str(),
                update.before.as_str(),
                update.after.as_str(),
            )
        }),
    );
    let check_aliases = async {
        for update in updates {
            if is_symbolic_ref(path, &update.name).await? {
                return Ok(Some(format!(
                    "push to symbolic reference {} is restricted",
                    update.name
                )));
            }
        }
        Ok::<_, anyhow::Error>(None)
    };
    let locks = crate::lfs_policy::conflict(store, repo_id, actor_id, |paths| async move {
        crate::lfs_policy::push(path, quarantine, updates, &paths).await
    });
    let (policies, rejection, locked) = tokio::try_join!(policies, check_aliases, locks)?;
    if locked {
        return Ok(Some(crate::lfs_policy::CONFLICT.to_owned()));
    }
    if rejection.is_some() {
        return Ok(rejection);
    }
    ensure!(updates.len() == policies.len(), "incomplete push policy");
    for (update, policy) in updates.iter().zip(policies) {
        match policy {
            PushRefPolicy::Allow => (),
            PushRefPolicy::Reject(message) => return Ok(Some(message)),
            PushRefPolicy::RequireFastForward => {
                if !is_fast_forward(path, quarantine, update).await? {
                    return Ok(Some(format!(
                        "{} is protected: force-push not allowed",
                        update.name
                    )));
                }
            }
        }
        if update.after.bytes().any(|byte| byte != b'0') && seen.insert(update.after.as_str()) {
            tips.push(update.after.clone());
        }
    }
    let scanned_mode = if tips.is_empty() {
        None
    } else {
        let mode = repo.secret_mode()?;
        if mode != SecretProtectionMode::Disabled {
            let result = scan_push_secrets(root, path, quarantine, &tips).await;
            let blocked = mode == SecretProtectionMode::Block
                && (!result.complete() || result.has_findings());
            if !result.complete() || result.has_findings() {
                let detail = result.audit_detail(blocked)?;
                let _ = store
                    .record_push_secret_scan(repo_id, pusher, &detail)
                    .await;
                let alert = result.alert();
                if blocked {
                    return Ok(Some(alert.map_or_else(
                        || "Forge secret protection: scan incomplete".into(),
                        |alert| format!("secret push protection blocked the change: {alert}"),
                    )));
                }
                *notice = Some(format!(
                    "Forge secret protection: {}",
                    alert.as_deref().unwrap_or("scan incomplete")
                ));
            }
        }
        Some(mode)
    };
    let staged_size = if !tips.is_empty() && repo.git_storage_limited {
        let repository = path.to_owned();
        Some(tokio::task::spawn_blocking(move || repository_bytes(&repository)).await??)
    } else {
        None
    };
    let current = store
        .push_policy_repository(repo_id, actor_id)
        .await?
        .context("repository unavailable")?;
    if selected_repository(root, repo_id, &current.namespace, &current.name)?.path != path {
        return Ok(Some("repository moved; retry the push".into()));
    }
    if !current.can_write || current.is_archived || current.username.as_deref() != Some(pusher) {
        return Ok(Some(
            "repository is no longer writable by this account".into(),
        ));
    }
    if repo.approval_root() != current.approval_root() || (repo.can_admin && !current.can_admin) {
        return Ok(Some(
            "repository permissions changed; retry the push".into(),
        ));
    }
    if current.maintenance_message.is_some() {
        return Ok(Some("Forge is in maintenance mode".into()));
    }
    if let Some(mode) = scanned_mode {
        if current.secret_mode()? != mode {
            return Ok(Some(
                "secret protection policy changed; retry the push".into(),
            ));
        }
        if current.git_storage_limited {
            let Some(size) = staged_size else {
                return Ok(Some("storage quota changed; retry the push".into()));
            };
            if !store.admit_push_git_storage(repo_id, size).await? {
                return Ok(Some("storage quota exceeded".into()));
            }
        }
    }
    if !ssh_key_current(store, ssh, actor_id).await? {
        return Ok(Some("SSH key no longer authorized".into()));
    }
    Ok(None)
}

async fn ssh_key_current(
    store: &Store,
    ssh: Option<SshReceiveCredential<'_>>,
    actor_id: i64,
) -> Result<bool> {
    match ssh {
        Some(credential) => Ok(store
            .identity_for_ssh_key(credential.fingerprint)
            .await?
            .is_some_and(|identity| identity.id == actor_id && credential.is_current())),
        None => Ok(true),
    }
}

async fn is_symbolic_ref(repo: &Path, reference: &str) -> Result<bool> {
    // Git can write through an alias to a different reference than the
    // policy checked. Git 2.29 provides the recursive form of this command.
    let status = tokio::process::Command::from(git_push_command(repo, None)?)
        .args(["symbolic-ref", "-q", reference])
        .stdout(Stdio::null())
        .kill_on_drop(true)
        .status()
        .await?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("could not inspect Git reference"),
    }
}

async fn is_fast_forward(
    repo: &Path,
    quarantine: Option<&Path>,
    update: &ReceiveUpdate,
) -> Result<bool> {
    let status = tokio::process::Command::from(git_push_command(repo, quarantine)?)
        .args(["merge-base", "--is-ancestor", &update.before, &update.after])
        .kill_on_drop(true)
        .status()
        .await?;
    match status.code() {
        Some(0) => Ok(true),
        Some(1) => Ok(false),
        _ => bail!("could not check Git ancestry"),
    }
}
