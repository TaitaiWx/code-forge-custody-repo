use std::{fs::File, path::Path};

use anyhow::{Context, Result, anyhow, ensure};
use forged_git::RepositoryMoveError;
use forged_store::{PipelineControlError, Repository, RepositoryTransferError, Store};

use crate::{
    Config,
    git_access::LOCK_TIMEOUT,
    repository_deletion::{DeletionOutcome, delete_pending},
    repository_transfer::transfer_pending,
};

pub(super) async fn archive(
    config: &Config,
    store: &Store,
    slug: &str,
    archived: bool,
) -> Result<()> {
    let repository = lookup(store, slug).await?;
    let _location = lock_location(&config.repos_dir(), repository.id).await?;
    store.set_archived(&repository, archived).await?;
    let action = if archived { "archived" } else { "unarchived" };
    println!("{action} {}/{}", repository.namespace, repository.name);
    Ok(())
}

pub(super) async fn delete(config: &Config, store: &Store, slug: &str) -> Result<()> {
    let repository = lookup(store, slug).await?;
    let root = config.repos_dir();
    let id = repository.id;
    let (_queue, _location) = lock_repository(&root, id).await?;
    let pending = store
        .prepare_cli_repository_deletion(&repository)
        .await
        .map_err(repository_error)?;
    let outcome = delete_pending(
        store,
        &root,
        id,
        &repository.namespace,
        &repository.name,
        pending,
    )
    .await?;
    if let DeletionOutcome::CleanupRequired(error) = outcome {
        eprintln!("repository {id} removed from catalog; file cleanup required: {error:#}");
    }
    println!("deleted {}/{}", repository.namespace, repository.name);
    Ok(())
}

pub(super) async fn transfer(
    config: &Config,
    store: &Store,
    slug: &str,
    new_owner: &str,
) -> Result<()> {
    ensure!(
        !new_owner.is_empty() && !new_owner.contains('\0') && new_owner.len() <= 1024,
        "invalid destination username"
    );
    let repository = lookup(store, slug).await?;
    let root = config.repos_dir();
    let id = repository.id;
    let (_queue, _location) = lock_repository(&root, id).await?;
    let _snapshot = forged_git::try_lock_repository_publications(&root)?
        .context("repository backup is in progress; retry transfer")?;
    ensure!(
        !forged_git::repository_transfer_pending(&root, id)?,
        "a previous repository transfer requires recovery"
    );
    let approval_root = store.push_approval_root(id).await?;
    let _approval = if let Some(organization) = approval_root {
        Some(
            forged_git::lock_repository_approval_policy(&root, organization, LOCK_TIMEOUT)
                .await
                .context("lock organization approval policy")?,
        )
    } else {
        None
    };
    let pending = store
        .prepare_cli_repository_transfer(&repository, new_owner, approval_root)
        .await
        .map_err(transfer_error)?;
    let transferred = transfer_pending(
        store,
        &root,
        id,
        &repository.namespace,
        &repository.name,
        pending,
    )
    .await
    .map_err(|error| match error {
        RepositoryMoveError::DestinationExists => anyhow!("destination Git path already exists"),
        RepositoryMoveError::RecoveryPending => {
            anyhow!("a previous repository operation requires recovery")
        }
        RepositoryMoveError::Unavailable(error) => error,
    })?;
    println!(
        "transferred {}/{} → {}/{}",
        repository.namespace, repository.name, transferred.namespace, transferred.name,
    );
    Ok(())
}

async fn lookup(store: &Store, slug: &str) -> Result<Repository> {
    let (namespace, name) = slug
        .rsplit_once('/')
        .context("expected namespace/repository")?;
    store.repository_named(namespace, name).await
}

async fn lock_repository(root: &Path, id: i64) -> Result<(forged_git::MergeQueueGuard, File)> {
    let queue = forged_git::lock_repository_merge_queue(root, id, LOCK_TIMEOUT)
        .await
        .context("lock repository policy")?;
    Ok((queue, lock_location(root, id).await?))
}

async fn lock_location(root: &Path, id: i64) -> Result<File> {
    let root = root.to_owned();
    tokio::task::spawn_blocking(move || {
        forged_git::lock_repository_location(&root, id, LOCK_TIMEOUT)
    })
    .await
    .context("join repository location lock")?
    .context("lock repository location")
}

fn repository_error(error: PipelineControlError) -> anyhow::Error {
    match error {
        PipelineControlError::RepositoryNotFound => anyhow!("repository not found"),
        PipelineControlError::RepositoryChanged => {
            anyhow!("repository changed; retry with the current path")
        }
        PipelineControlError::Unavailable(error) => error,
        error => anyhow!("repository operation failed: {error:?}"),
    }
}

fn transfer_error(error: RepositoryTransferError) -> anyhow::Error {
    use RepositoryTransferError::*;
    match error {
        Repository(error) => repository_error(error),
        UnknownNamespace => anyhow!("destination user not found"),
        NameTaken => anyhow!("destination already has a repository with that name"),
        WikiCollision => anyhow!("destination Wiki path belongs to another repository"),
        ActivePipelines => anyhow!("finish or cancel active CI pipelines before transferring"),
        ActiveUploads => anyhow!("finish active uploads before transferring"),
        Quota => anyhow!("destination storage quota exceeded"),
        Unavailable(error) => error,
        error => anyhow!("repository transfer failed: {error:?}"),
    }
}
