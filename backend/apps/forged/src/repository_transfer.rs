use std::path::Path;

use anyhow::Context;
use forged_git::RepositoryMoveError;
use forged_store::{PendingRepositoryTransfer, ReadableRepository, Store};

/// The caller holds the repository locks and the publication lock until this finishes.
pub(crate) async fn transfer_pending(
    store: &Store,
    root: &Path,
    id: i64,
    owner: &str,
    name: &str,
    pending: PendingRepositoryTransfer,
) -> Result<ReadableRepository, RepositoryMoveError> {
    let root = root.to_owned();
    let target = pending.repository().namespace.clone();
    let (old, new, repository_name) = (owner.to_owned(), target.clone(), name.to_owned());
    let move_wiki = pending.move_wiki();
    let moved = tokio::task::spawn_blocking(move || {
        forged_git::move_repository(&root, id, &old, &new, &repository_name, move_wiki)
    })
    .await
    .context("join repository transfer")??;

    match pending.commit().await {
        Ok(repo) => {
            if let Some(moved) = moved
                && let Err(error) = moved.finish()
            {
                eprintln!(
                    "repository transfer cleanup at {} failed: {error:#}",
                    moved.journal().display()
                );
            }
            Ok(repo)
        }
        Err(error) => {
            if let Some(moved) = moved {
                match store
                    .recover_failed_repository_deletion(id, owner, name, || moved.rollback())
                    .await
                {
                    Ok(true) => {}
                    Ok(false) => {
                        let committed = store.repository_transfer_location(id).await.is_ok_and(
                            |(current_owner, current_name)| {
                                current_owner == target && current_name == name
                            },
                        );
                        if !committed || moved.finish().is_err() {
                            eprintln!(
                                "repository transfer recovery required at {}",
                                moved.journal().display()
                            );
                        }
                    }
                    Err(recovery) => eprintln!(
                        "repository transfer recovery required at {}: {recovery:#}",
                        moved.journal().display()
                    ),
                }
            }
            Err(error.into())
        }
    }
}
