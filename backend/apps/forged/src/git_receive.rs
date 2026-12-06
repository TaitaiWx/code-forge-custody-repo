use std::{
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use forged_git::{
    GitProcess, MergeDriverPolicy, PackTransport, ReadRepository, ReceiveEnvironment,
    RepositoryReceivePolicyLock, SshReceiveCredential,
};
use forged_store::{Identity, ReadableRepository, Store};

use crate::{
    Config,
    git_access::{self, AccessError, LOCK_TIMEOUT},
};

pub(crate) struct ReceiveSettings {
    data: PathBuf,
    repositories: PathBuf,
    journal: PathBuf,
    executable: PathBuf,
    database_driver: &'static str,
    database_url: String,
    merge_drivers: MergeDriverPolicy,
}

pub(crate) struct PreparedReceive {
    repo_id: i64,
    repository: ReadRepository,
    policy: RepositoryReceivePolicyLock,
}

#[derive(Debug)]
pub(crate) enum ReceiveError {
    Repository(AccessError),
    ReadOnly,
    Maintenance,
    PolicyUnavailable(anyhow::Error),
}

impl ReceiveSettings {
    pub(crate) fn new(config: &Config) -> Result<Self> {
        forged_git::check_receive_git()?;
        let merge_drivers = MergeDriverPolicy::from_json(&config.git_merge_drivers)
            .context("configure Git merge drivers")?;
        let (database_driver, database_url) = if config.uses_postgres() {
            ("postgres", config.postgres_dsn()?)
        } else {
            ("sqlite", String::new())
        };
        let repositories = config
            .repos_dir()
            .canonicalize()
            .context("resolve Git storage root")?;
        let journal = repositories.join(".forged-push-outbox");
        let mut directory = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            directory.mode(0o700);
        }
        directory
            .recursive(true)
            .create(&journal)
            .context("create Git push journal")?;
        ensure!(
            fs::symlink_metadata(&journal)?.is_dir(),
            "invalid Git push journal directory"
        );
        Ok(Self {
            data: config
                .data_dir
                .canonicalize()
                .context("resolve Forge data directory")?,
            journal,
            repositories,
            executable: std::env::current_exe().context("resolve Forge hook executable")?,
            database_driver,
            database_url,
            merge_drivers,
        })
    }

    pub(crate) fn repositories(&self) -> &Path {
        &self.repositories
    }

    pub(crate) fn merge_drivers(&self) -> &MergeDriverPolicy {
        &self.merge_drivers
    }

    pub(crate) async fn prepare(
        &self,
        store: &Store,
        repository: ReadableRepository,
        actor: &Identity,
    ) -> Result<PreparedReceive, ReceiveError> {
        if !repository.can_write {
            return Err(ReceiveError::ReadOnly);
        }
        // Follow Go's queue → repository location → group policy lock order.
        let queue = forged_git::lock_repository_receive_policy(
            &self.repositories,
            repository.id,
            LOCK_TIMEOUT,
        )
        .await
        .map_err(ReceiveError::PolicyUnavailable)?;
        let (current, git) =
            git_access::open_authorized(store, &self.repositories, repository, Some(actor.id))
                .await
                .map_err(ReceiveError::Repository)?;
        if !current.can_write {
            return Err(ReceiveError::ReadOnly);
        }
        let policy = store
            .push_policy_repository(current.id, actor.id)
            .await
            .map_err(ReceiveError::PolicyUnavailable)?
            .ok_or(ReceiveError::Repository(AccessError::Moved))?;
        if !policy.can_write
            || policy.is_archived
            || policy.username.as_deref() != Some(actor.username.as_str())
        {
            return Err(ReceiveError::ReadOnly);
        }
        if policy.maintenance_message.is_some() {
            return Err(ReceiveError::Maintenance);
        }
        let approval_root = store
            .push_approval_root(current.id)
            .await
            .map_err(ReceiveError::PolicyUnavailable)?;
        let policy = queue
            .lock_approvals(approval_root, LOCK_TIMEOUT)
            .await
            .map_err(ReceiveError::PolicyUnavailable)?;
        Ok(PreparedReceive {
            repo_id: current.id,
            repository: git,
            policy,
        })
    }

    pub(crate) async fn spawn(
        &self,
        prepared: PreparedReceive,
        actor: &Identity,
        ssh: Option<SshReceiveCredential<'_>>,
    ) -> Result<GitProcess> {
        let environment = ReceiveEnvironment {
            data_dir: &self.data,
            db_driver: self.database_driver,
            database_url: &self.database_url,
            executable: &self.executable,
            journal_dir: &self.journal,
            repo_id: prepared.repo_id,
            pusher: &actor.username,
            pusher_id: actor.id,
            ssh,
        };
        let transport = if ssh.is_some() {
            PackTransport::Ssh
        } else {
            PackTransport::Http
        };
        prepared
            .repository
            .spawn_receive_pack(&environment, prepared.policy, transport)
            .await
    }
}
