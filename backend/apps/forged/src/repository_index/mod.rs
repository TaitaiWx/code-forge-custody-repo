mod history;
mod license;
mod tree;
pub(crate) use tree::index_files as text_files;

use std::time::Duration;

use anyhow::{Context, Result};
use forged_git::ReadRepository;
use forged_store::{
    AccountCredential, Identity, PullRequestError, ReadableRepository, Repository, RepositoryIndex,
    RepositoryLicense, RepositoryMetadata, Store,
};

pub(crate) enum MetadataKind {
    Contributors,
    License,
}

pub(crate) async fn refresh_metadata(
    store: &Store,
    repo: &ReadableRepository,
    actor: &Identity,
    credential: AccountCredential<'_>,
    git: &ReadRepository,
    kind: MetadataKind,
) -> Result<(), PullRequestError> {
    let _index_lock = git.lock_index(Duration::from_secs(5)).await?;
    let head = git.resolve_branch_commit(&repo.default_branch).await?;
    let still_current =
        async { Ok(git.resolve_branch_commit(&repo.default_branch).await? == head) };
    let deadline = Duration::from_secs(20);
    let contributors;
    let license;
    let metadata = match kind {
        MetadataKind::Contributors => {
            contributors = if let Some(head) = &head {
                tokio::time::timeout(deadline, history::contributors(git, head))
                    .await
                    .context("repository contributor calculation timed out")??
            } else {
                Vec::new()
            };
            RepositoryMetadata::Contributors(&contributors)
        }
        MetadataKind::License => {
            license = if let Some(head) = &head {
                let (path, bytes) = tokio::time::timeout(deadline, tree::license_file(git, head))
                    .await
                    .context("repository license detection timed out")??;
                RepositoryLicense {
                    spdx: license::detect_license(&bytes).into(),
                    path,
                }
            } else {
                RepositoryLicense::default()
            };
            RepositoryMetadata::License(&license)
        }
    };
    store
        .replace_repository_metadata(repo, actor, credential, metadata, still_current)
        .await
}

pub(crate) async fn refresh(
    store: &Store,
    repository: &Repository,
    git: &ReadRepository,
    commit: &str,
) -> Result<()> {
    let _index_lock = git.lock_index(Duration::from_secs(5)).await?;
    let Some(current) = store.repository_by_id(repository.id).await? else {
        return Ok(());
    };
    if current.default_branch != repository.default_branch {
        return Ok(());
    }
    let reference = format!("refs/heads/{}", repository.default_branch);
    if !matches_tip(git, &reference, commit).await? {
        return Ok(());
    }
    let ((license_path, license_bytes), contributors, files) = tokio::try_join!(
        tree::license_file(git, commit),
        history::contributors(git, commit),
        tree::stage_files(git, commit),
    )?;
    if !matches_tip(git, &reference, commit).await? {
        return Ok(());
    }
    store
        .replace_repository_index(
            RepositoryIndex {
                id: repository.id,
                branch: &repository.default_branch,
                license_spdx: license::detect_license(&license_bytes),
                license_path: &license_path,
                contributors: &contributors,
            },
            files,
            matches_tip(git, &reference, commit),
        )
        .await
}

async fn matches_tip(repo: &ReadRepository, reference: &str, commit: &str) -> Result<bool> {
    Ok(repo.ref_object_id(reference).await?.as_deref() == Some(commit))
}
