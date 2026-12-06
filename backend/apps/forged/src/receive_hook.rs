use std::{
    collections::HashSet,
    env,
    io::{self, Read},
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};

use anyhow::{Context, Result, bail, ensure};
use forged_git::{
    ReceiveUpdate, SshCertificateValidity, SshReceiveCredential, git_push_command,
    parse_received_updates, scan_push_secrets, selected_repository,
};
use forged_store::{PushRefPolicy, SecretProtectionMode, Store};

use crate::{Access, Config, journal_repo, open_store, repository_storage::repository_bytes};

const MAX_UPDATE_BYTES: u64 = 512 * 1024;
const HOOK_TIMEOUT: Duration = Duration::from_secs(60);

pub(crate) async fn run(config: &Config) -> Result<()> {
    let updates = read_updates().context("invalid or oversized Git update list")?;
    // Git forwards hook stderr to the client. Keep platform and database
    // errors out of the response, including paths and connection strings.
    match tokio::time::timeout(HOOK_TIMEOUT, check(config, &updates)).await {
        Ok(Ok(None)) => Ok(()),
        Ok(Ok(Some(message))) => bail!("{message}"),
        Ok(Err(_)) | Err(_) => bail!("push policy unavailable"),
    }
}

fn read_updates() -> Result<Vec<ReceiveUpdate>> {
    let mut raw = Vec::new();
    io::stdin()
        .lock()
        .take(MAX_UPDATE_BYTES + 1)
        .read_to_end(&mut raw)?;
    ensure!(
        raw.len() as u64 <= MAX_UPDATE_BYTES,
        "update list exceeds the size limit"
    );
    parse_received_updates(raw.as_slice())
}

async fn check(config: &Config, updates: &[ReceiveUpdate]) -> Result<Option<String>> {
    let repo_id = journal_repo()?;
    let actor_id = env::var("FORGED_PUSHER_ID")?.parse::<i64>()?;
    let pusher = env::var("FORGED_PUSHER")?;
    let ssh_fingerprint = match env::var("FORGED_PUSHER_SSH_FINGERPRINT") {
        Ok(value) => Some(value),
        Err(env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let validity = match env::var("FORGED_PUSHER_SSH_CERT_VALIDITY") {
        Ok(value) => {
            ensure!(
                ssh_fingerprint.is_some(),
                "missing SSH credential for certificate validity"
            );
            let (after, before) = value
                .split_once(':')
                .context("invalid SSH certificate validity")?;
            Some(SshCertificateValidity {
                valid_after: after.parse()?,
                valid_before: before.parse()?,
            })
        }
        Err(env::VarError::NotPresent) => None,
        Err(error) => return Err(error.into()),
    };
    let ssh = ssh_fingerprint
        .as_deref()
        .map(|fingerprint| SshReceiveCredential {
            fingerprint,
            validity,
        });
    let path = PathBuf::from(env::var_os("FORGED_REPO_PATH").context("missing repository path")?);
    ensure!(
        repo_id > 0 && actor_id > 0 && !pusher.is_empty(),
        "invalid receiver identity"
    );
    ensure!(
        path.is_absolute() && path == env::current_dir()?,
        "invalid receiver directory"
    );
    if config.uses_postgres() {
        // This dedicated hook process resolves TLS and pgpass paths the same
        // way as the server opening its own database connection.
        let server_dir =
            env::var_os("FORGED_HOOK_SERVER_DIR").context("missing server directory")?;
        env::set_current_dir(server_dir)?;
    }
    let root = config.repos_dir().canonicalize()?;
    ensure!(
        config.uses_postgres() || config.db_path().is_file(),
        "Forge database unavailable"
    );
    let store = open_store(config, Access::ReadWrite).await?;
    let result = check_policy(
        PushContext {
            store: &store,
            root: &root,
            path: &path,
            repo_id,
            actor_id,
            pusher: &pusher,
            ssh,
        },
        updates,
    )
    .await?;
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

struct PushContext<'a> {
    store: &'a Store,
    root: &'a Path,
    path: &'a Path,
    repo_id: i64,
    actor_id: i64,
    pusher: &'a str,
    ssh: Option<SshReceiveCredential<'a>>,
}

async fn check_policy(
    context: PushContext<'_>,
    updates: &[ReceiveUpdate],
) -> Result<Option<String>> {
    let PushContext {
        store,
        root,
        path,
        repo_id,
        actor_id,
        pusher,
        ssh,
    } = context;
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

    let advertised_default = if repo.org_id.is_some() {
        tokio::fs::read_to_string(path.join("HEAD"))
            .await?
            .trim()
            .strip_prefix("ref: refs/heads/")
            .map(str::to_owned)
    } else {
        None
    };
    let quarantine = env::var_os("GIT_QUARANTINE_PATH").map(PathBuf::from);
    let mut tips = Vec::new();
    let mut seen = HashSet::new();
    for update in updates {
        if is_symbolic_ref(path, &update.name).await? {
            return Ok(Some(format!(
                "push to symbolic reference {} is restricted",
                update.name
            )));
        }
        match store
            .check_push_ref(
                &repo,
                advertised_default.as_deref(),
                &update.name,
                &update.before,
                &update.after,
            )
            .await?
        {
            PushRefPolicy::Allow => (),
            PushRefPolicy::Reject(message) => return Ok(Some(message)),
            PushRefPolicy::RequireFastForward => {
                if !is_fast_forward(path, quarantine.as_deref(), update).await? {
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
        let mode = store.repo_secret_protection(repo_id).await?;
        if mode != SecretProtectionMode::Disabled {
            let result = scan_push_secrets(root, path, quarantine.as_deref(), &tips).await;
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
                eprintln!(
                    "Forge secret protection: {}",
                    alert.as_deref().unwrap_or("scan incomplete")
                );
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
    if repo.can_admin && !current.can_admin {
        return Ok(Some(
            "repository permissions changed; retry the push".into(),
        ));
    }
    if current.maintenance_message.is_some() {
        return Ok(Some("Forge is in maintenance mode".into()));
    }
    if let Some(mode) = scanned_mode {
        if store.repo_secret_protection(repo_id).await? != mode {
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
