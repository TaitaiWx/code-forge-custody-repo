mod policy;
mod transport;

pub(crate) use policy::{DestinationError, Policy};

use std::fs::File;
use std::{
    io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Result, anyhow};
use chrono::Utc;
use forged_git::RepositoryReadLock;
use forged_store::{PushMirror, PushMirrorSource, PushMirrorWork, Store};
use tokio::time::{sleep, timeout};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

const POLL_INTERVAL: Duration = Duration::from_secs(2);
const LOCATION_TIMEOUT: Duration = Duration::from_secs(1);
const SYNC_TIMEOUT: Duration = Duration::from_secs(5 * 60);
const REFRESH_INTERVAL_MS: i64 = 10 * 60 * 1_000;

struct Synchronizer {
    root: PathBuf,
    data_dir: PathBuf,
    store: Store,
    policy: Arc<Policy>,
}

// Keep the locks with the Git process until cancellation cleanup reaps it.
struct AttemptLocks {
    location: RepositoryReadLock,
    _mirror: File,
    _owner: Option<File>,
}

pub(crate) async fn run(
    root: PathBuf,
    data_dir: PathBuf,
    store: Store,
    policy: Arc<Policy>,
    stop: CancellationToken,
) {
    if !policy.available() {
        return;
    }
    let synchronizer = Synchronizer {
        root,
        data_dir,
        store,
        policy,
    };
    tokio::join!(synchronizer.worker(&stop), synchronizer.worker(&stop));
}

impl Synchronizer {
    async fn worker(&self, stop: &CancellationToken) {
        loop {
            let work = tokio::select! {
                biased;
                _ = stop.cancelled() => return,
                result = self.process_one() => result,
            };
            match work {
                Ok(true) => continue,
                Ok(false) => {}
                Err(error) => eprintln!("could not process push mirror queue: {error:#}"),
            }
            tokio::select! {
                _ = stop.cancelled() => return,
                _ = sleep(POLL_INTERVAL) => {}
            }
        }
    }

    async fn process_one(&self) -> Result<bool> {
        let candidates = self
            .store
            .due_push_mirrors(Utc::now().timestamp_millis(), 32)
            .await?;
        for work in candidates {
            let id = work.id;
            match self.process(work).await {
                Ok(true) => return Ok(true),
                Ok(false) => {}
                Err(error) => eprintln!("could not process push mirror {id}: {error:#}"),
            }
        }
        Ok(false)
    }

    async fn process(&self, work: PushMirrorWork) -> Result<bool> {
        let Some(location) = hold_location(&self.root, work.repo_id).await? else {
            return Ok(false);
        };
        let Some(mirror_lock) = forged_git::try_lock_push_mirror(&self.root, work.id).await? else {
            return Ok(false);
        };
        let Some(mirror) = self.store.get_push_mirror(work.repo_id, work.id).await? else {
            return Ok(false);
        };
        if !mirror.config.enabled || mirror.next_run_at_ms > Utc::now().timestamp_millis() {
            return Ok(false);
        }
        let Some(mut source) = self.store.push_mirror_source(work.repo_id).await? else {
            return Ok(false);
        };
        let owner_lock = if let Some(owner) = source.personal_owner_id {
            let result =
                forged_git::lock_personal_mirrors_for_read(&self.root, owner, LOCATION_TIMEOUT)
                    .await;
            let Some(lock) = skip_busy(result)? else {
                return Ok(false);
            };
            // Account retirement takes the matching exclusive lock before changing its status.
            let Some(current) = self.store.push_mirror_source(work.repo_id).await? else {
                return Ok(false);
            };
            if current.personal_owner_id != Some(owner) {
                return Ok(false);
            }
            source = current;
            Some(lock)
        } else {
            None
        };
        let locks = Arc::new(AttemptLocks {
            location,
            _mirror: mirror_lock,
            _owner: owner_lock,
        });
        self.store.start_push_mirror(mirror.id).await?;
        let result = timeout(SYNC_TIMEOUT, self.sync(Arc::clone(&locks), source, &mirror)).await;
        let (status, reason) = match result {
            Ok(Ok(0)) => ("success", String::new()),
            Ok(Ok(conflicts)) => (
                "diverged",
                format!("{conflicts} destination refs have independent changes"),
            ),
            Ok(Err(error)) => ("failed", error.to_string()),
            Err(_) => (
                "failed",
                "the destination did not finish within five minutes".to_owned(),
            ),
        };
        let interval = if status == "success" {
            REFRESH_INTERVAL_MS
        } else {
            (30_000_i64 << mirror.failures.clamp(0, 5)).min(REFRESH_INTERVAL_MS)
        };
        self.store
            .finish_push_mirror(
                &mirror,
                status,
                &reason,
                Utc::now().timestamp_millis() + interval,
            )
            .await?;
        Ok(true)
    }

    async fn sync(
        &self,
        locks: Arc<AttemptLocks>,
        source: PushMirrorSource,
        mirror: &PushMirror,
    ) -> Result<usize> {
        let config = &mirror.config;
        let destination = self.policy.destination(&config.url)?;
        let credential = if config.credential.is_empty() {
            Zeroizing::new(String::new())
        } else {
            let key = crate::ci_secret_crypto::load_key(&self.data_dir)
                .await
                .map_err(|_| anyhow!("the mirror credential could not be decrypted"))?;
            crate::ci_secret_crypto::decrypt(&key, &config.credential)
                .ok_or_else(|| anyhow!("the mirror credential could not be decrypted"))?
        };
        let src = source.repository;
        let repo = locks
            .location
            .open(&src.namespace, &src.name)
            .await
            .map_err(|_| anyhow!("could not open the source Git repository"))?
            .ok_or_else(|| anyhow!("could not open the source Git repository"))?;
        // A checkpoint contains only refs observed at or acknowledged by the destination.
        transport::sync(
            &repo,
            locks,
            &destination,
            &config.username,
            credential.as_str(),
            &mirror.synced_refs,
            config.prune_deleted,
            config.overwrite_diverged,
            |refs| async move {
                self.store
                    .save_push_mirror_refs(mirror.id, &refs)
                    .await
                    .map_err(|_| {
                        anyhow!("could not record the destination refs after synchronization")
                    })
            },
        )
        .await
    }
}

async fn hold_location(root: &Path, id: i64) -> Result<Option<RepositoryReadLock>> {
    skip_busy(forged_git::lock_repository_for_read(root, id, LOCATION_TIMEOUT).await)
}

fn skip_busy<T>(result: Result<T>) -> Result<Option<T>> {
    match result {
        Ok(lock) => Ok(Some(lock)),
        Err(error)
            if error.chain().any(|cause| {
                cause
                    .downcast_ref::<io::Error>()
                    .is_some_and(|error| error.kind() == io::ErrorKind::WouldBlock)
            }) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}
