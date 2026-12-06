use crate::read_process::{command_for_path, lock_git_shared};
use crate::{GitProcess, PackTransport, ReadRepository, nofollow_options};
use anyhow::{Context, Result, ensure};
use sha2::{Digest, Sha256};
use std::ffi::{CString, OsStr, OsString};
use std::fs::{self, File, Permissions};
use std::io::{self, Read, Write};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, SystemTime, UNIX_EPOCH};
use tempfile::{Builder, TempDir};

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

// Fingerprints of the complete Go-managed scripts, including historical
// pre-receive versions shipped before secret scanning and ref journaling.
const GO_PRE_RECEIVE: &[&str] = &[
    "8f3f7a527a3c46e90f424c00a191df64284cb777bb36eb89078e87a711c918ab",
    "e1ce19307c46931084aa9725c9f3065755ad8226c83fb088e61d0d5fa0affb25",
    "8a6cd8bdcc2429cd289e23b770b8c8c346cca6fab2b9ccbb45aebfd271133938",
];
const GO_REFERENCE_TRANSACTION: &[&str] =
    &["57a9e6bfc334aa15e70b5e6cdc50f33b8b214fc776036ee5192e41162876ebe6"];

pub struct ReceiveEnvironment<'a> {
    pub data_dir: &'a Path,
    pub db_driver: &'a str,
    pub database_url: &'a str,
    pub executable: &'a Path,
    pub journal_dir: &'a Path,
    pub repo_id: i64,
    pub pusher: &'a str,
    pub pusher_id: i64,
    pub ssh: Option<SshReceiveCredential<'a>>,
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
/// lock order used by Go's transfers and repository settings.
pub struct RepositoryReceiveQueueLock {
    root: PathBuf,
    repo_id: i64,
    _lock: File,
}

pub struct RepositoryReceivePolicyLock {
    _approval: Option<File>,
    queue: RepositoryReceiveQueueLock,
}

pub async fn lock_repository_receive_policy(
    root: &Path,
    repo_id: i64,
    timeout: Duration,
) -> Result<RepositoryReceiveQueueLock> {
    let (root, lock) = lock_git_shared(root, ".forged-merge-queue", repo_id, timeout)
        .await
        .context("lock Git repository push policy")?;
    Ok(RepositoryReceiveQueueLock {
        root,
        repo_id,
        _lock: lock,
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

impl RepositoryReceiveQueueLock {
    /// Take the organization lock after opening the repository location and
    /// resolving the repository's current approval root.
    pub async fn lock_approvals(
        self,
        approval_root_id: Option<i64>,
        timeout: Duration,
    ) -> Result<RepositoryReceivePolicyLock> {
        let approval = match approval_root_id {
            Some(id) => Some(lock_repository_approval_policy(&self.root, id, timeout).await?),
            None => None,
        };
        Ok(RepositoryReceivePolicyLock {
            _approval: approval,
            queue: self,
        })
    }
}

impl ReadRepository {
    pub async fn advertise_receive_pack(&self) -> Result<Vec<u8>> {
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
        let (status, bytes) = self.spawn(command)?.capture_stdout().await?;
        ensure!(
            status.success(),
            "git receive-pack advertisement failed: {status}"
        );
        Ok(bytes)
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
        let (status, output) = self.spawn(config)?.capture_stdout().await?;
        ensure!(
            status.success() || status.code() == Some(1) && output.is_empty(),
            "could not inspect repository Git hook configuration"
        );
        check_hook_config(&self.path, &output)?;

        let directory = self.path.join("hooks");
        tokio::task::spawn_blocking(move || check_repository_hooks(&directory)).await?
    }

    pub async fn spawn_receive_pack(
        &self,
        environment: &ReceiveEnvironment<'_>,
        policy: RepositoryReceivePolicyLock,
        transport: PackTransport,
    ) -> Result<GitProcess> {
        ensure!(
            self.id == environment.repo_id
                && self.id == policy.queue.repo_id
                && self.root == policy.queue.root,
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

        self.check_receive_hooks().await?;

        let root = self.root.clone();
        let hooks = tokio::task::spawn_blocking(move || create_receive_hooks(&root)).await??;
        let mut receive_id = [0; 16];
        getrandom::fill(&mut receive_id)
            .map_err(|_| anyhow::anyhow!("could not generate Git receive identifier"))?;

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
            "receive-pack",
        ]);
        match transport {
            PackTransport::Http => command.arg("--stateless-rpc"),
            PackTransport::Ssh => command.stderr(Stdio::piped()),
        };
        command
            .arg(&self.path)
            .stdin(Stdio::piped())
            .env(
                "FORGED_DATA_DIR",
                std::path::absolute(environment.data_dir)?,
            )
            .env("FORGED_DB_DRIVER", environment.db_driver)
            .env("FORGED_DATABASE_URL", environment.database_url)
            .env("FORGED_REPO_ID", environment.repo_id.to_string())
            .env("FORGED_REPO_PATH", &self.path)
            .env("FORGED_PUSHER", environment.pusher)
            .env("FORGED_PUSHER_ID", environment.pusher_id.to_string())
            .env("FORGED_REF_EXECUTABLE", environment.executable)
            .env(
                "FORGED_REF_JOURNAL",
                std::path::absolute(environment.journal_dir)?,
            )
            .env("FORGED_PUSH_RECEIVE_ID", hex::encode(receive_id));
        if let Some(ssh) = environment.ssh {
            command.env("FORGED_PUSHER_SSH_FINGERPRINT", ssh.fingerprint);
            if let Some(validity) = ssh.validity {
                command.env(
                    "FORGED_PUSHER_SSH_CERT_VALIDITY",
                    format!("{}:{}", validity.valid_after, validity.valid_before),
                );
            }
        }
        if environment.db_driver == "postgres" {
            // SQLx inherits these PostgreSQL defaults, including credentials
            // supplied outside the URL. Don't inherit the rest of the server environment.
            for key in [
                "HOME",
                "PGHOSTADDR",
                "PGHOST",
                "PGPORT",
                "PGDATABASE",
                "PGUSER",
                "PGPASSWORD",
                "PGPASSFILE",
                "PGSSLMODE",
                "PGSSLROOTCERT",
                "PGSSLCERT",
                "PGSSLKEY",
                "PGAPPNAME",
                "PGOPTIONS",
            ] {
                if let Some(value) = std::env::var_os(key) {
                    command.env(key, value);
                }
            }
            command.env("FORGED_HOOK_SERVER_DIR", std::env::current_dir()?);
        }
        let mut process = self.spawn(command)?;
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

    for (name, managed) in [
        ("pre-receive", GO_PRE_RECEIVE),
        ("reference-transaction", GO_REFERENCE_TRANSACTION),
        ("update", &[][..]),
        ("proc-receive", &[][..]),
        ("post-receive", &[][..]),
        ("post-update", &[][..]),
        ("push-to-checkout", &[][..]),
        ("post-index-change", &[][..]),
        ("pre-auto-gc", &[][..]),
    ] {
        let path = directory.join(name);
        let metadata = match fs::symlink_metadata(&path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error).with_context(|| format!("inspect Git hook {name}")),
        };
        ensure!(metadata.is_file(), "unsupported repository Git hook {name}");
        if metadata.permissions().mode() & 0o111 == 0 {
            continue;
        }

        ensure!(
            !managed.is_empty(),
            "unsupported repository Git hook {name}"
        );
        let mut content = Vec::new();
        nofollow_options()
            .read(true)
            .open(path)
            .with_context(|| format!("open Git hook {name}"))?
            .take(4096)
            .read_to_end(&mut content)?;
        let digest = hex::encode(Sha256::digest(content));
        ensure!(
            managed.contains(&digest.as_str()),
            "unsupported repository Git hook {name}"
        );
    }
    Ok(())
}

pub(crate) fn create_receive_hooks(root: &Path) -> Result<TempDir> {
    let hooks = Builder::new()
        .prefix(".forged-receive-")
        .permissions(Permissions::from_mode(0o700))
        .tempdir_in(root)
        .context("create private Git receive hooks directory")?;
    for (name, script) in [
        ("pre-receive", PRE_RECEIVE),
        ("reference-transaction", REFERENCE_TRANSACTION),
    ] {
        let path = hooks.path().join(name);
        let mut file = nofollow_options()
            .create_new(true)
            .write(true)
            .open(&path)?;
        file.write_all(script.as_bytes())?;
        file.set_permissions(Permissions::from_mode(0o700))?;
        // Git silently ignores hooks it cannot execute. Check using the same
        // access mode as Git to catch a noexec mount before accepting a push.
        let path = CString::new(path.as_os_str().as_bytes())?;
        if unsafe { libc::access(path.as_ptr(), libc::X_OK) } != 0 {
            return Err(io::Error::last_os_error())
                .with_context(|| format!("execute Git hook {name}"));
        }
    }
    Ok(hooks)
}
