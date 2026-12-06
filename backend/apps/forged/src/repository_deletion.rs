use std::{
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use forged_store::{PendingRepositoryDeletion, Store};
use serde::Serialize;

const DELETION_MANIFEST: &str = "repository.json";

pub(crate) enum DeletionOutcome {
    Removed,
    CleanupRequired(anyhow::Error),
}

pub(crate) fn verify_repository_files(root: &Path, id: i64, owner: &str, name: &str) -> Result<()> {
    ParkedRepository::locate(root, id, owner, name)?
        .context("repository Git directory is missing")?;
    Ok(())
}

/// Keep the policy and repository location locks for both the move and commit.
pub(crate) async fn delete_pending(
    store: &Store,
    root: &Path,
    id: i64,
    owner: &str,
    name: &str,
    pending: PendingRepositoryDeletion,
) -> Result<DeletionOutcome> {
    let park_wiki = pending.park_wiki();
    let move_root = root.to_owned();
    let (park_owner, park_name) = (owner.to_owned(), name.to_owned());
    let (_snapshot, parked) = tokio::task::spawn_blocking(move || {
        let snapshot = forged_git::try_lock_repository_publications(&move_root)?
            .context("repository backup is in progress; retry deletion")?;
        let parked = ParkedRepository::park(&move_root, id, &park_owner, &park_name, park_wiki)
            .context("park repository for deletion")?;
        Ok::<_, anyhow::Error>((snapshot, parked))
    })
    .await
    .context("join repository filesystem move")??;
    if let Err(error) = pending.commit().await {
        if let Some(parked) = parked {
            let recovery = store
                .recover_failed_repository_deletion(id, owner, name, || parked.restore())
                .await;
            match recovery {
                Ok(true) => {}
                Ok(false) => eprintln!(
                    "retained repository {id} files at {}",
                    parked.directory.display()
                ),
                Err(error) => eprintln!(
                    "repository {id} recovery required at {}: {error:#}",
                    parked.directory.display()
                ),
            }
        }
        return Err(error);
    }
    let Some(parked) = parked else {
        return Ok(DeletionOutcome::Removed);
    };
    // The slug can now belong to another repository. Remove only the private
    // directory created by this deletion attempt.
    let root = root.to_owned();
    let cleanup = tokio::task::spawn_blocking(move || parked.remove(&root, id))
        .await
        .context("join repository directory cleanup")
        .and_then(|result| result);
    Ok(match cleanup {
        Ok(()) => DeletionOutcome::Removed,
        Err(error) => DeletionOutcome::CleanupRequired(error),
    })
}

struct ParkedRepository {
    live: PathBuf,
    directory: PathBuf,
    wiki: Option<PathBuf>,
    layout: forged_git::RepositoryLayout,
}

#[derive(Serialize)]
struct DeletionManifest<'a> {
    repository_id: i64,
    namespace: &'a str,
    name: &'a str,
    includes_wiki: bool,
}

impl ParkedRepository {
    fn locate(root: &Path, id: i64, owner: &str, name: &str) -> anyhow::Result<Option<Self>> {
        let root = root.canonicalize().context("resolve repository root")?;
        ensure!(
            !forged_git::repository_transfer_pending(&root, id)?,
            "repository transfer requires recovery"
        );
        let active = forged_git::selected_repository(&root, id, owner, name)?;
        let live = &active.path;
        let missing = || {
            ensure!(
                active.layout == forged_git::RepositoryLayout::Slug,
                "active ID repository is missing"
            );
            Ok(None)
        };
        let parent = live.parent().context("repository parent is missing")?;
        let mut current = root.clone();
        for component in parent.strip_prefix(&root)?.components() {
            current.push(component);
            match fs::symlink_metadata(&current) {
                Ok(metadata) => ensure!(metadata.is_dir(), "invalid repository parent"),
                Err(error) if error.kind() == io::ErrorKind::NotFound => return missing(),
                Err(error) => return Err(error).context("inspect repository parent"),
            }
        }
        let directory = parent.join(format!(".forged-delete-{id}"));
        match fs::symlink_metadata(&directory) {
            Ok(_) => anyhow::bail!(
                "previous deletion requires recovery at {}",
                directory.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("inspect repository deletion directory"),
        }
        match fs::symlink_metadata(live) {
            Ok(metadata) => ensure!(metadata.is_dir(), "invalid repository directory"),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return missing(),
            Err(error) => return Err(error).context("inspect repository directory"),
        }
        active.verify_identity(id)?;
        ensure!(
            fs::symlink_metadata(live.join("HEAD")).is_ok_and(|entry| entry.is_file())
                && fs::symlink_metadata(live.join("objects")).is_ok_and(|entry| entry.is_dir()),
            "repository directory is not a bare Git repository"
        );
        Ok(Some(Self {
            live: active.path,
            directory,
            wiki: None,
            layout: active.layout,
        }))
    }

    fn park(
        root: &Path,
        id: i64,
        owner: &str,
        name: &str,
        park_wiki: bool,
    ) -> anyhow::Result<Option<Self>> {
        let Some(mut parked) = Self::locate(root, id, owner, name)? else {
            if park_wiki {
                match forged_git::wiki_path(root, owner, name)?.symlink_metadata() {
                    Ok(_) => {
                        anyhow::bail!("repository Git directory is missing while a wiki remains")
                    }
                    Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                    Err(error) => return Err(error).context("inspect repository Wiki"),
                }
            }
            return Ok(None);
        };
        let wiki = forged_git::wiki_sibling(&parked.live)?;
        let wiki = if park_wiki || parked.layout == forged_git::RepositoryLayout::Id {
            match fs::symlink_metadata(&wiki) {
                Ok(metadata) => {
                    ensure!(
                        metadata.is_dir()
                            && fs::symlink_metadata(wiki.join("HEAD"))?.is_file()
                            && fs::symlink_metadata(wiki.join("objects"))?.is_dir(),
                        "invalid repository Wiki directory"
                    );
                    forged_git::verify_wiki_identity(&wiki, id)?;
                    Some(wiki)
                }
                Err(error) if error.kind() == io::ErrorKind::NotFound => None,
                Err(error) => return Err(error).context("inspect repository Wiki"),
            }
        } else {
            None
        };
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder.create(&parked.directory)?;
        let manifest_path = parked.directory.join(DELETION_MANIFEST);
        let prepare = (|| -> anyhow::Result<()> {
            let mut manifest = File::create_new(&manifest_path)?;
            serde_json::to_writer(
                &mut manifest,
                &DeletionManifest {
                    repository_id: id,
                    namespace: owner,
                    name,
                    includes_wiki: wiki.is_some(),
                },
            )?;
            manifest.sync_all()?;
            parked.sync()?;
            forged_git::rename_exclusive(&parked.live, &parked.directory.join("repository"))
        })();
        if let Err(error) = prepare {
            let _ = fs::remove_file(&manifest_path);
            let _ = fs::remove_dir(&parked.directory);
            return Err(error).context("stage repository in its deletion directory");
        }
        if let Some(wiki) = wiki {
            if let Err(error) = forged_git::rename_exclusive(&wiki, &parked.directory.join("wiki"))
            {
                if let Err(restore) = parked.restore() {
                    eprintln!(
                        "recover repository {id} at {}: {restore:#}",
                        parked.directory.display()
                    );
                }
                return Err(error).context("stage Wiki in its deletion directory");
            }
            parked.wiki = Some(wiki);
        }
        if let Err(error) = parked.sync() {
            if let Err(restore) = parked.restore() {
                eprintln!(
                    "repository {id} recovery required at {}: {restore:#}",
                    parked.directory.display()
                );
            }
            return Err(error).context("persist repository directory move");
        }
        Ok(Some(parked))
    }

    fn sync(&self) -> anyhow::Result<()> {
        File::open(&self.directory)?.sync_all()?;
        File::open(self.live.parent().context("repository parent is missing")?)?.sync_all()?;
        Ok(())
    }

    fn restore(&self) -> anyhow::Result<()> {
        if let Some(wiki) = &self.wiki {
            forged_git::rename_exclusive(&self.directory.join("wiki"), wiki)
                .context("restore repository Wiki directory")?;
        }
        forged_git::rename_exclusive(&self.directory.join("repository"), &self.live)
            .context("restore repository directory to its active path")?;
        fs::remove_file(self.directory.join(DELETION_MANIFEST))?;
        fs::remove_dir(&self.directory)?;
        File::open(self.live.parent().context("repository parent is missing")?)?.sync_all()?;
        Ok(())
    }

    fn remove(self, root: &Path, id: i64) -> anyhow::Result<()> {
        fs::remove_dir_all(&self.directory)
            .with_context(|| format!("remove {}", self.directory.display()))?;
        if self.layout == forged_git::RepositoryLayout::Id {
            forged_git::remove_deleted_repository_layout(&root.canonicalize()?, id)?;
        }
        Ok(())
    }
}
