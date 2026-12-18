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
    _hooks: forged_git::ReceiveHooks,
    pub(crate) channel: forged_git::ReceiveChannel,
    repositories: PathBuf,
    journal: PathBuf,
    executable: PathBuf,
    merge_drivers: MergeDriverPolicy,
}

pub(crate) struct PreparedReceive {
    store: Store,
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
    pub(crate) async fn new(config: &Config) -> Result<Self> {
        forged_git::check_receive_git()?;
        let merge_drivers = MergeDriverPolicy::from_json(&config.git_merge_drivers)
            .context("configure Git merge drivers")?;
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
            _hooks: forged_git::receive_hooks(&repositories).await?,
            channel: forged_git::ReceiveChannel::new()?,
            journal,
            repositories,
            executable: std::env::current_exe().context("resolve Forge hook executable")?,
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
        // Acquire locks in queue → repository location → group policy order.
        let queue =
            forged_git::PushAdmission::acquire(&self.repositories, repository.id, LOCK_TIMEOUT)
                .await
                .map_err(ReceiveError::PolicyUnavailable)?;
        forged_concurrency::CiTiming::capture().record("push_admitted", actor.id);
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
        let policy = queue
            .lock_approvals(policy.approval_root(), LOCK_TIMEOUT)
            .await
            .map_err(ReceiveError::PolicyUnavailable)?;
        Ok(PreparedReceive {
            store: store.clone(),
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
        let repo_id = prepared.repository.repository_id();
        let environment = ReceiveEnvironment {
            channel: &self.channel,
            executable: &self.executable,
            journal_dir: &self.journal,
            repo_id,
            pusher: &actor.username,
            pusher_id: actor.id,
        };
        let transport = if ssh.is_some() {
            PackTransport::Ssh
        } else {
            PackTransport::Http
        };
        let ssh = ssh.map(|key| (key.fingerprint.to_owned(), key.validity));
        let actor = actor.clone();
        let root = self.repositories.clone();
        let store = prepared.store;
        prepared
            .repository
            .spawn_receive_pack(
                &environment,
                prepared.policy,
                transport,
                move |peer, path| async move {
                    let ssh = ssh
                        .as_ref()
                        .map(|(fingerprint, validity)| SshReceiveCredential {
                            fingerprint,
                            validity: *validity,
                        });
                    let context = crate::receive_hook::PushContext {
                        store: &store,
                        root: &root,
                        path: &path,
                        repo_id,
                        actor_id: actor.id,
                        pusher: &actor.username,
                        ssh,
                    };
                    crate::receive_hook::serve(peer, context).await;
                },
            )
            .await
    }
}
