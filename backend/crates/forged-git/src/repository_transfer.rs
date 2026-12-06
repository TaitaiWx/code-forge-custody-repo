use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{Layout, layout::create_private_dir, rename_exclusive, verify_repository_identity};

const TRANSFER_DIRECTORY: &str = ".forged-transfers";

#[derive(Debug)]
pub enum RepositoryMoveError {
    DestinationExists,
    RecoveryPending,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for RepositoryMoveError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<io::Error> for RepositoryMoveError {
    fn from(error: io::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

#[derive(Deserialize, Serialize)]
struct TransferIntent {
    repository_id: i64,
    name: String,
    source_namespace: String,
    target_namespace: String,
    includes_wiki: bool,
}

struct MovePath {
    source: PathBuf,
    destination: PathBuf,
}

pub struct MovedRepository {
    journal: PathBuf,
    paths: Vec<MovePath>,
}

impl MovedRepository {
    /// The database still owns the source slug. Restore in reverse order and
    /// keep the intent if any path cannot be restored without overwriting data.
    pub fn rollback(&self) -> Result<()> {
        for path in self.paths.iter().rev() {
            rename_exclusive(&path.destination, &path.source)
                .context("restore path after failed transfer")?;
            path.sync_parents()?;
        }
        self.finish()
    }

    pub fn finish(&self) -> Result<()> {
        fs::remove_file(&self.journal)?;
        sync_parent(&self.journal)
    }

    pub fn journal(&self) -> &Path {
        &self.journal
    }
}

impl MovePath {
    fn sync_parents(&self) -> Result<()> {
        sync_parent(&self.source)?;
        sync_parent(&self.destination)
    }
}

/// Check before initiating writes that require a stable and present Git path.
pub fn repository_transfer_pending(root: &Path, id: i64) -> Result<bool> {
    ensure!(id > 0, "invalid repository transfer identity");
    let directory = root.join(TRANSFER_DIRECTORY);
    match fs::symlink_metadata(&directory) {
        Ok(metadata) => ensure!(metadata.is_dir(), "invalid repository transfer directory"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    }
    path_exists(&intent_path(&directory, id))
}

/// Move slug-based storage under the exclusive location lock before the
/// catalog transaction commits. ID-based storage stays at its current path.
pub fn move_repository(
    root: &Path,
    id: i64,
    from: &str,
    to: &str,
    name: &str,
    move_wiki: bool,
) -> Result<Option<MovedRepository>, RepositoryMoveError> {
    use RepositoryMoveError::*;
    let root = root
        .canonicalize()
        .context("resolve repository storage root")?;
    if repository_transfer_pending(&root, id)? {
        return Err(RecoveryPending);
    }
    let active = crate::selected_repository(&root, id, from, name)?;
    if active.layout == crate::RepositoryLayout::Id {
        inspect_parents(&root, &active.path, false)?;
        if deletion_pending(&active.path, id)? {
            return Err(RecoveryPending);
        }
        if !crate::read_process::inspect_repository(&root, &active.path)? {
            return Err(anyhow::anyhow!("active ID repository is missing or invalid").into());
        }
        active.verify_identity(id)?;
        return Ok(None);
    }
    let layout = Layout::new(root.clone(), PathBuf::new());
    let source = active.path;
    let destination = layout.legacy_path(to, name)?;
    inspect_parents(&root, &source, false)?;
    if deletion_pending(&source, id)? {
        return Err(RecoveryPending);
    }
    check_bare_repository(&source)?;
    verify_repository_identity(&source, id)?;
    inspect_parents(&root, &destination, true)?;
    if deletion_pending(&destination, id)? {
        return Err(RecoveryPending);
    }
    let source_wiki = crate::wiki_path(&root, from, name)?;
    let destination_wiki = crate::wiki_path(&root, to, name)?;
    if path_exists(&destination)? || path_exists(&destination_wiki)? {
        return Err(DestinationExists);
    }
    crate::provision::stamp_repository_identity(&source, id)?;
    let mut plan = vec![MovePath {
        source,
        destination,
    }];
    if move_wiki && path_exists(&source_wiki)? {
        check_bare_repository(&source_wiki)?;
        crate::verify_wiki_identity(&source_wiki, id)?;
        crate::wiki::stamp_wiki_identity(&source_wiki, id)?;
        plan.push(MovePath {
            source: source_wiki,
            destination: destination_wiki,
        });
    }
    let directory = root.join(TRANSFER_DIRECTORY);
    create_private_dir(&directory)?;
    sync_parent(&directory)?;
    let journal = intent_path(&directory, id);
    write_intent(
        &journal,
        &TransferIntent {
            repository_id: id,
            name: name.into(),
            source_namespace: from.into(),
            target_namespace: to.into(),
            includes_wiki: plan.len() == 2,
        },
    )?;
    let mut moved = MovedRepository {
        journal,
        paths: Vec::with_capacity(plan.len()),
    };
    for path in plan {
        if let Err(error) = rename_exclusive(&path.source, &path.destination) {
            let collision = error
                .downcast_ref::<io::Error>()
                .is_some_and(|error| error.kind() == io::ErrorKind::AlreadyExists);
            let outcome = if collision {
                DestinationExists
            } else {
                Unavailable(error)
            };
            return failed_move(moved, outcome);
        }
        moved.paths.push(path);
    }
    for path in &moved.paths {
        if let Err(error) = path.sync_parents() {
            return failed_move(moved, Unavailable(error));
        }
    }
    Ok(Some(moved))
}

/// Resolve a durable intent against the current database namespace. The caller
/// must stop other writers and hold the repository's exclusive location lock.
pub fn recover_repository_transfer(
    root: &Path,
    id: i64,
    namespace: &str,
    name: &str,
) -> Result<bool> {
    let root = root
        .canonicalize()
        .context("resolve repository storage root")?;
    if !repository_transfer_pending(&root, id)? {
        return Ok(false);
    }
    let journal = intent_path(&root.join(TRANSFER_DIRECTORY), id);
    let intent = read_intent(&journal)?;
    ensure!(
        intent.repository_id == id && intent.name == name,
        "transfer intent does not match the database repository"
    );
    let alternate = if namespace == intent.source_namespace {
        &intent.target_namespace
    } else {
        ensure!(
            namespace == intent.target_namespace,
            "database namespace is not in the transfer intent"
        );
        &intent.source_namespace
    };
    let layout = Layout::new(root.clone(), PathBuf::new());
    let live = layout.legacy_path(namespace, name)?;
    let alternate_path = layout.legacy_path(alternate, name)?;
    inspect_parents(&root, &live, false)?;
    inspect_parents(&root, &alternate_path, false)?;
    ensure!(
        !deletion_pending(&live, id)? && !deletion_pending(&alternate_path, id)?,
        "repository deletion also requires recovery"
    );
    let mut plan = Vec::with_capacity(2);
    if let Some(path) = recovery_path(live, alternate_path, id, crate::provision::read_identity)? {
        plan.push(path);
    }
    if intent.includes_wiki
        && let Some(path) = recovery_path(
            crate::wiki_path(&root, namespace, name)?,
            crate::wiki_path(&root, alternate, name)?,
            id,
            crate::wiki::read_wiki_identity,
        )?
    {
        plan.push(path);
    }
    for path in plan {
        rename_exclusive(&path.source, &path.destination)?;
        path.sync_parents()?;
    }
    fs::remove_file(&journal)?;
    sync_parent(&journal)?;
    Ok(true)
}

fn recovery_path(
    live: PathBuf,
    alternate: PathBuf,
    id: i64,
    identity: impl Fn(&Path) -> Result<Option<i64>>,
) -> Result<Option<MovePath>> {
    let owned = |path: &Path| -> Result<bool> {
        if !path_exists(path)? {
            return Ok(false);
        }
        let is_directory = fs::symlink_metadata(path)?.is_dir();
        Ok(is_directory && identity(path)? == Some(id))
    };
    if owned(&live)? {
        check_bare_repository(&live)?;
        ensure!(
            !owned(&alternate)?,
            "both paths claim the repository being recovered"
        );
        return Ok(None);
    }
    ensure!(
        !path_exists(&live)?,
        "recovery destination is already occupied"
    );
    ensure!(
        owned(&alternate)?,
        "could not find the marked repository to recover"
    );
    check_bare_repository(&alternate)?;
    Ok(Some(MovePath {
        source: alternate,
        destination: live,
    }))
}

fn failed_move(
    moved: MovedRepository,
    outcome: RepositoryMoveError,
) -> Result<Option<MovedRepository>, RepositoryMoveError> {
    if let Err(error) = moved.rollback() {
        eprintln!(
            "repository transfer recovery required at {}: {error:#}",
            moved.journal().display()
        );
        return Err(RepositoryMoveError::RecoveryPending);
    }
    Err(outcome)
}

fn intent_path(directory: &Path, id: i64) -> PathBuf {
    directory.join(format!("{id}.json"))
}

fn write_intent(path: &Path, intent: &TransferIntent) -> Result<()> {
    let parent = path.parent().context("transfer intent parent is missing")?;
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    serde_json::to_writer(file.as_file_mut(), intent)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist_noclobber(path).map_err(|error| error.error)?;
    sync_parent(path)
}

fn read_intent(path: &Path) -> Result<TransferIntent> {
    let mut options = crate::nofollow_options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.read(true).open(path)?;
    let metadata = file.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= 8192,
        "invalid repository transfer intent"
    );
    let mut contents = Vec::with_capacity(metadata.len() as usize);
    file.take(8193).read_to_end(&mut contents)?;
    ensure!(contents.len() <= 8192, "invalid repository transfer intent");
    serde_json::from_slice(&contents).context("read repository transfer intent")
}

fn check_bare_repository(path: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(path)?.is_dir()
            && fs::symlink_metadata(path.join("HEAD"))?.is_file()
            && fs::symlink_metadata(path.join("objects"))?.is_dir(),
        "expected a bare Git repository"
    );
    Ok(())
}

pub(crate) fn inspect_parents(root: &Path, path: &Path, create: bool) -> Result<()> {
    let parent = path.parent().context("repository parent is missing")?;
    let mut current = root.to_path_buf();
    for component in parent.strip_prefix(root)?.components() {
        current.push(component);
        if create {
            create_private_dir(&current)?;
            sync_parent(&current)?;
        } else {
            ensure!(
                fs::symlink_metadata(&current)?.is_dir(),
                "invalid repository parent directory"
            );
        }
    }
    Ok(())
}

pub(crate) fn path_exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

pub(crate) fn deletion_pending(path: &Path, id: i64) -> Result<bool> {
    path_exists(&path.with_file_name(format!(".forged-delete-{id}")))
}

pub(crate) fn sync_parent(path: &Path) -> Result<()> {
    let parent = path.parent().context("repository parent is missing")?;
    File::open(parent)?.sync_all()?;
    Ok(())
}
