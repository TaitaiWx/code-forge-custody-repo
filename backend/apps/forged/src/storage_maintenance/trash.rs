use std::path::Path;

use anyhow::{Context, Result, ensure};
use chrono::{DateTime, TimeDelta, Utc};
use forged_store::{StorageMaintenanceJob, Store, TrashResource};
use tokio_util::sync::CancellationToken;

use crate::{
    git_access::LOCK_TIMEOUT,
    repository_deletion::{DeletionOutcome, delete_pending},
};

#[derive(Default)]
struct PurgeProgress {
    seen: i64,
    repositories: i64,
    packages: i64,
    accounts: i64,
    failures: i64,
}

pub(super) async fn purge_if_due(
    store: &Store,
    repositories: &Path,
    retention_days: i64,
    stop: &CancellationToken,
) -> Result<()> {
    let kind = StorageMaintenanceJob::TrashPurge;
    let now = Utc::now();
    let Some(cutoff) = super::retention_cutoff(now, retention_days) else {
        return Ok(());
    };
    if !store
        .storage_maintenance_due(kind, now - TimeDelta::days(1))
        .await?
    {
        return Ok(());
    }
    let job = store.start_storage_maintenance(kind).await?;
    let mut progress = PurgeProgress::default();
    let result = progress.purge(store, repositories, cutoff, stop).await;
    let purged = progress.repositories + progress.packages + progress.accounts;
    let mut notes = format!(
        "purged {} repositories and {} packages, retired {} accounts; {} failures",
        progress.repositories, progress.packages, progress.accounts, progress.failures
    );
    if let Err(error) = &result {
        notes.push_str(&format!("; purge interrupted: {error}"));
    }
    store
        .finish_storage_maintenance(
            kind,
            job,
            result.is_ok() && progress.failures == 0,
            progress.seen,
            purged,
            &notes,
        )
        .await?;
    result
}

impl PurgeProgress {
    async fn purge(
        &mut self,
        store: &Store,
        repositories: &Path,
        cutoff: DateTime<Utc>,
        stop: &CancellationToken,
    ) -> Result<()> {
        for resource in [
            TrashResource::Repository,
            TrashResource::Package,
            TrashResource::Account,
        ] {
            let mut after = 0;
            loop {
                ensure!(!stop.is_cancelled(), "trash purge interrupted");
                let candidates = store
                    .expired_trash_candidates(resource, after, cutoff)
                    .await?;
                if candidates.is_empty() {
                    break;
                }
                for id in candidates {
                    ensure!(!stop.is_cancelled(), "trash purge interrupted");
                    after = id;
                    self.seen += 1;
                    let result = match resource {
                        TrashResource::Repository => {
                            self.purge_repository(store, repositories, id, cutoff).await
                        }
                        TrashResource::Package => store.purge_expired_package(id, cutoff).await,
                        TrashResource::Account => {
                            retire_account(store, repositories, id, cutoff).await
                        }
                    };
                    match result {
                        Ok(false) => {}
                        Ok(true) => match resource {
                            TrashResource::Repository => self.repositories += 1,
                            TrashResource::Package => self.packages += 1,
                            TrashResource::Account => self.accounts += 1,
                        },
                        Err(error) => {
                            self.failures += 1;
                            eprintln!("trash entry {id} purge failed: {error:#}");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    async fn purge_repository(
        &mut self,
        store: &Store,
        root: &Path,
        id: i64,
        cutoff: DateTime<Utc>,
    ) -> Result<bool> {
        let _policy = forged_git::lock_repository_merge_queue(root, id, LOCK_TIMEOUT).await?;
        let lock_root = root.to_owned();
        let _location = tokio::task::spawn_blocking(move || {
            forged_git::lock_repository_location(&lock_root, id, LOCK_TIMEOUT)
        })
        .await
        .context("join repository location lock")??;
        let Some((repo, pending)) = store.prepare_repository_purge(id, cutoff).await? else {
            return Ok(false);
        };
        let result = delete_pending(store, root, id, &repo.owner, &repo.name, pending).await?;
        if let DeletionOutcome::CleanupRequired(error) = result {
            self.failures += 1;
            eprintln!("repository {id} purge cleanup failed: {error:#}");
        }
        Ok(true)
    }
}

async fn retire_account(
    store: &Store,
    root: &Path,
    id: i64,
    cutoff: DateTime<Utc>,
) -> Result<bool> {
    let root = root.to_owned();
    let _mirrors = tokio::task::spawn_blocking(move || {
        forged_git::lock_personal_mirrors(&root, id, LOCK_TIMEOUT)
    })
    .await
    .context("join personal mirror lock")??;
    store.retire_expired_account(id, cutoff).await
}
