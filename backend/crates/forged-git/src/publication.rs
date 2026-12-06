use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use serde::{Deserialize, Serialize};
use tempfile::NamedTempFile;

use crate::{
    REPOSITORY_LOCATION_LOCKS, RepositoryProvisionError,
    active_layout::{
        LayoutState, REPOSITORY_DIRECTORY, clear_uncommitted_active_state, layout_paths,
        publish_new_active_state, read_state,
    },
    layout::create_private_dir,
    lock_repository_location, nofollow_options, open_git_lock,
    provision::{STAGED_REPOSITORY, read_identity, stamp_repository_identity},
    read_process::inspect_repository,
    rename_exclusive,
    repository_transfer::{deletion_pending, inspect_parents, path_exists, sync_parent},
    repository_transfer_pending, wiki_sibling,
};

pub(crate) const PENDING_DIRECTORY: &str = ".forged-repository-publications";
const SNAPSHOT_LOCKS: &str = ".forged-repository-snapshots";
const STAGING_PREFIX: &str = ".forged-create-";
const MAX_RECORD_BYTES: u64 = 1024;

/// Holds the repository location lock until the catalog commit is resolved.
/// Dropping an ID publication leaves its durable intent for recovery.
pub struct RepositoryPublication(Option<PendingPublication>, RepositoryPublicationLock);

impl RepositoryPublication {
    pub(crate) fn slug(snapshot: RepositoryPublicationLock) -> Self {
        Self(None, snapshot)
    }

    /// Resolve the durable intent using the outcome of the catalog commit, or
    /// the current primary catalog row while recovering under this lock.
    pub async fn complete(self, catalog_exists: bool) -> Result<()> {
        let Self(pending, snapshot) = self;
        if let Some(pending) = pending {
            tokio::task::spawn_blocking(move || {
                let _snapshot = snapshot;
                pending.complete(catalog_exists)
            })
            .await
            .context("join repository publication finalization")??;
        }
        Ok(())
    }
}

pub struct RepositoryPublicationLock {
    _file: File,
}

/// Keep catalog and directory changes outside the backup's snapshot window.
pub fn try_lock_repository_publications(root: &Path) -> Result<Option<RepositoryPublicationLock>> {
    Ok(try_snapshot_lock(root, FileExt::try_lock_shared)?
        .map(|file| RepositoryPublicationLock { _file: file }))
}

/// Keep repository publication, transfer and deletion out of a backup snapshot.
pub fn try_lock_repository_snapshot(root: &Path) -> Result<Option<File>> {
    try_snapshot_lock(root, FileExt::try_lock_exclusive)
}

fn try_snapshot_lock(root: &Path, lock: fn(&File) -> io::Result<()>) -> Result<Option<File>> {
    let file = open_git_lock(root, SNAPSHOT_LOCKS, 1)?;
    match lock(&file) {
        Ok(()) => Ok(Some(file)),
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => Ok(None),
        Err(error) => Err(error).context("lock repository snapshot"),
    }
}

struct PendingPublication {
    root: PathBuf,
    id: i64,
    staging_directory: PathBuf,
    _location: File,
}

#[derive(Deserialize, Serialize)]
struct PublicationRecord {
    repository_id: i64,
    staging_directory: String,
}

pub(crate) fn publish_id(
    root: &Path,
    id: i64,
    legacy: &Path,
    legacy_wiki: &Path,
    prepared: &Path,
    snapshot: RepositoryPublicationLock,
) -> Result<RepositoryPublication, RepositoryProvisionError> {
    // The caller already holds a catalog transaction. An ID fresh from the
    // durable allocator should have no contenders. Do not wait for recovery.
    let location = lock_repository_location(root, id, Duration::ZERO)?;
    let live = layout_paths(root).id_path(id)?;
    let wiki = wiki_sibling(&live)?;
    if legacy_paths_occupied(root, legacy, legacy_wiki)?
        || exists_in_tree(root, &live)?
        || exists_in_tree(root, &wiki)?
    {
        return Err(RepositoryProvisionError::ExistingDirectory);
    }
    ensure_pristine_publication(root, id, &live)?;
    inspect_parents(root, &live, true)?;
    let temporary = tempfile::Builder::new()
        .prefix(STAGING_PREFIX)
        .tempdir_in(root.join(REPOSITORY_DIRECTORY))
        .context("prepare durable repository staging")?;
    let staging_directory = temporary.path();
    ensure_staging_volume(root, staging_directory, &live)?;
    let name = staging_directory
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| valid_staging_name(name))
        .context("invalid repository staging directory")?;
    let record = PublicationRecord {
        repository_id: id,
        staging_directory: name.to_owned(),
    };
    let staged = staging_directory.join(STAGED_REPOSITORY);
    rename_exclusive(prepared, &staged).context("move repository into durable staging")?;
    stamp_repository_identity(&staged, id)?;
    sync_parent(prepared).context("sync preparation directory")?;
    sync_parent(&staged).context("sync repository staging directory")?;
    sync_parent(staging_directory).context("sync repository staging root")?;
    let intent = write_record(root, &record)?;
    // Once the intent is visible, keep the staging directory for recovery
    // even when syncing the intent or publishing the final path fails.
    let staging_directory = temporary.keep();
    sync_parent(&intent).context("sync repository publication intent")?;
    rename_exclusive(&staged, &live).map_err(|error| {
        if error
            .downcast_ref::<io::Error>()
            .is_some_and(|error| error.kind() == io::ErrorKind::AlreadyExists)
        {
            RepositoryProvisionError::ExistingDirectory
        } else {
            RepositoryProvisionError::Unavailable(error)
        }
    })?;
    sync_parent(&live).context("sync ID repository shard")?;
    sync_parent(&staged).context("sync repository staging directory")?;
    publish_new_active_state(root, id).context("publish active ID repository layout")?;
    Ok(RepositoryPublication(
        Some(PendingPublication {
            root: root.to_owned(),
            id,
            staging_directory,
            _location: location,
        }),
        snapshot,
    ))
}

pub(crate) fn require_namespace_storage(root: &Path, id: i64) -> Result<()> {
    let live = layout_paths(root).id_path(id)?;
    ensure!(
        !exists_in_tree(root, &live)? && !exists_in_tree(root, &wiki_sibling(&live)?)?,
        "an ID repository already occupies the catalog ID"
    );
    ensure_pristine_publication(root, id, &live)
}

fn ensure_pristine_publication(root: &Path, id: i64, live: &Path) -> Result<()> {
    ensure!(
        read_state(root, id)?.is_none()
            && !repository_publication_pending(root, id)?
            && !repository_transfer_pending(root, id)?
            && !deletion_pending(live, id)?
            && !exists_in_tree(root, &orphan_path(live)?)?,
        "repository ID already has storage state"
    );
    Ok(())
}

fn ensure_staging_volume(root: &Path, staging: &Path, live: &Path) -> Result<()> {
    ensure!(
        staging.parent() == Some(root.join(REPOSITORY_DIRECTORY).as_path()),
        "repository staging directory must be in ID storage"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let shard = live
            .parent()
            .context("ID repository has no storage shard")?;
        ensure!(
            fs::metadata(staging)?.dev() == fs::metadata(shard)?.dev(),
            "repository staging and destination are on different filesystems"
        );
    }
    Ok(())
}

pub(crate) fn legacy_paths_occupied(root: &Path, repository: &Path, wiki: &Path) -> Result<bool> {
    Ok(exists_in_tree(root, repository)? || exists_in_tree(root, wiki)?)
}

fn exists_in_tree(root: &Path, path: &Path) -> Result<bool> {
    let mut current = root.to_path_buf();
    for component in path.strip_prefix(root)?.components() {
        current.push(component);
        match fs::symlink_metadata(&current) {
            Ok(metadata) => ensure!(
                current.as_path() == path || metadata.is_dir(),
                "invalid repository publication parent: {}",
                current.display()
            ),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error).context("inspect repository publication path"),
        }
    }
    Ok(true)
}

/// List the dedicated pending directory, including unfinished pre-rename intents.
pub fn pending_repository_publications(root: &Path) -> Result<Vec<i64>> {
    let directory = root.join(PENDING_DIRECTORY);
    if !pending_directory_exists(&directory)? {
        return Ok(Vec::new());
    }
    let mut ids = Vec::new();
    for item in fs::read_dir(&directory).context("open repository publication directory")? {
        let name = item?.file_name();
        let Some(number) = name.to_str().and_then(|name| name.strip_suffix(".json")) else {
            continue;
        };
        if let Ok(id) = number.parse::<i64>()
            && id > 0
            && id.to_string() == number
        {
            ids.push(id);
        }
    }
    ids.sort_unstable();
    Ok(ids)
}

/// Claim pending recovery without waiting on a live repository publisher.
pub fn claim_repository_publication(root: &Path, id: i64) -> Result<Option<RepositoryPublication>> {
    let root = root.canonicalize().context("resolve repository root")?;
    if !repository_publication_pending(&root, id)? {
        return Ok(None);
    }
    let Some(snapshot) = try_lock_repository_publications(&root)? else {
        return Ok(None);
    };
    let location = open_git_lock(&root, REPOSITORY_LOCATION_LOCKS, id)?;
    match FileExt::try_lock_exclusive(&location) {
        Ok(()) => {}
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
        Err(error) => return Err(error).context("lock pending repository publication"),
    }
    let Some(record) = read_record(&root, id)? else {
        return Ok(None);
    };
    let staging_directory = root
        .join(REPOSITORY_DIRECTORY)
        .join(record.staging_directory);
    Ok(Some(RepositoryPublication(
        Some(PendingPublication {
            root,
            id,
            staging_directory,
            _location: location,
        }),
        snapshot,
    )))
}

impl PendingPublication {
    fn complete(self, catalog_exists: bool) -> Result<()> {
        let root = &self.root;
        let id = self.id;
        let live = layout_paths(root).id_path(id)?;
        let staged = self.staging_directory.join(STAGED_REPOSITORY);
        let orphan = orphan_path(&live)?;
        let state = read_state(root, id)?;
        ensure!(
            !matches!(state, Some(LayoutState::Moving { .. }))
                && !repository_transfer_pending(root, id)?,
            "repository migration or transfer also requires recovery"
        );
        let live_present = owned_repository(root, &live, id)?;
        let staged_present = owned_repository(root, &staged, id)?;
        let orphan_present = owned_repository(root, &orphan, id)?;
        ensure!(
            u8::from(live_present) + u8::from(staged_present) + u8::from(orphan_present) <= 1,
            "multiple directories match the pending repository publication"
        );
        let active = matches!(state, Some(LayoutState::Active));
        if catalog_exists {
            ensure!(
                active && live_present,
                "catalog repository is missing its active ID directory"
            );
        } else {
            ensure!(
                !exists_in_tree(root, &wiki_sibling(&live)?)? && !deletion_pending(&live, id)?,
                "unexpected Wiki or pending deletion for uncommitted repository"
            );
            ensure!(
                !active || live_present || orphan_present,
                "active ID layout is missing its uncommitted repository"
            );
            if live_present || staged_present {
                let source = if live_present { &live } else { &staged };
                inspect_parents(root, &orphan, true)?;
                rename_exclusive(source, &orphan).context("isolate uncommitted repository")?;
                sync_parent(source).context("sync uncommitted repository source")?;
                sync_parent(&orphan).context("sync isolated repository")?;
            } else if orphan_present {
                // Re-sync a recovered move before forgetting the Active marker.
                sync_parent_if_present(root, &live)?;
                sync_parent_if_present(root, &staged)?;
                sync_parent(&orphan).context("sync isolated repository")?;
            }
            clear_uncommitted_active_state(root, id)?;
        }
        match fs::remove_dir(&self.staging_directory) {
            Ok(()) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error).context("remove empty repository staging directory"),
        }
        sync_parent_if_present(root, &self.staging_directory)?;
        let record = record_path(root, id);
        fs::remove_file(&record).context("clear repository publication intent")?;
        sync_parent(&record).context("sync cleared repository publication intent")
    }
}

fn owned_repository(root: &Path, path: &Path, id: i64) -> Result<bool> {
    if !exists_in_tree(root, path)? {
        return Ok(false);
    }
    ensure!(
        inspect_repository(root, path)? && read_identity(path)? == Some(id),
        "invalid Git directory at pending publication path {}",
        path.display()
    );
    Ok(true)
}

fn sync_parent_if_present(root: &Path, path: &Path) -> Result<()> {
    let parent = path.parent().context("repository parent is missing")?;
    if exists_in_tree(root, parent)? {
        inspect_parents(root, path, false)?;
        sync_parent(path)?;
    }
    Ok(())
}

fn orphan_path(live: &Path) -> Result<PathBuf> {
    let shard = live
        .parent()
        .context("ID repository has no storage shard")?;
    let name = live
        .file_name()
        .context("ID repository has no directory name")?;
    Ok(shard.join(".orphaned").join(name))
}

fn valid_staging_name(name: &str) -> bool {
    name.strip_prefix(STAGING_PREFIX).is_some_and(|suffix| {
        (1..=32).contains(&suffix.len()) && suffix.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

fn record_path(root: &Path, id: i64) -> PathBuf {
    root.join(PENDING_DIRECTORY).join(format!("{id}.json"))
}

fn pending_directory_exists(directory: &Path) -> Result<bool> {
    match fs::symlink_metadata(directory) {
        Ok(metadata) => {
            ensure!(
                metadata.is_dir(),
                "invalid repository publication directory"
            );
            Ok(true)
        }
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error).context("inspect repository publication directory"),
    }
}

pub(crate) fn repository_publication_pending(root: &Path, id: i64) -> Result<bool> {
    ensure!(id > 0, "invalid repository publication ID");
    Ok(pending_directory_exists(&root.join(PENDING_DIRECTORY))?
        && path_exists(&record_path(root, id))?)
}

fn write_record(root: &Path, record: &PublicationRecord) -> Result<PathBuf> {
    let directory = root.join(PENDING_DIRECTORY);
    create_private_dir(&directory)?;
    sync_parent(&directory)?;
    let path = record_path(root, record.repository_id);
    let mut file = NamedTempFile::new_in(&directory)?;
    serde_json::to_writer(file.as_file_mut(), record)?;
    file.write_all(b"\n")?;
    file.as_file().sync_all()?;
    file.persist_noclobber(&path).map_err(|error| error.error)?;
    Ok(path)
}

fn read_record(root: &Path, id: i64) -> Result<Option<PublicationRecord>> {
    if !pending_directory_exists(&root.join(PENDING_DIRECTORY))? {
        return Ok(None);
    }
    let mut options = nofollow_options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.read(true).open(record_path(root, id)) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open repository publication intent"),
    };
    ensure!(
        file.metadata()?.is_file(),
        "invalid repository publication intent"
    );
    let mut data = Vec::new();
    file.take(MAX_RECORD_BYTES + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= MAX_RECORD_BYTES,
        "oversized repository publication intent"
    );
    let record: PublicationRecord =
        serde_json::from_slice(&data).context("decode repository publication intent")?;
    ensure!(
        record.repository_id == id && valid_staging_name(&record.staging_directory),
        "invalid repository publication identity or staging directory"
    );
    Ok(Some(record))
}
