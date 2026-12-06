use std::{
    fs::{self, OpenOptions},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use crate::{
    Layout,
    layout::{create_private_dir, snapshot},
    provision::{read_identity, stamp_repository_identity},
    read_process::inspect_repository,
    rename_exclusive,
    repository_transfer::{deletion_pending, inspect_parents, path_exists, sync_parent},
    repository_transfer_pending, verify_repository_identity, verify_wiki_identity,
    wiki::{read_wiki_identity, stamp_wiki_identity, wiki_sibling},
};

pub(crate) const STATE_DIRECTORY: &str = ".forged-layouts";
pub(crate) const REPOSITORY_DIRECTORY: &str = ".forged-repositories";
const MAX_RECORD_SIZE: u64 = 8192;

#[derive(Clone, Copy, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RepositoryLayout {
    Slug,
    Id,
}

#[derive(Serialize)]
pub struct ActiveRepository {
    pub path: PathBuf,
    pub layout: RepositoryLayout,
}

impl ActiveRepository {
    pub fn snapshot(
        &self,
        root: &Path,
        id: i64,
        verify_objects: bool,
    ) -> Result<crate::RepoSnapshot> {
        ensure!(
            inspect_repository(root, &self.path)?,
            "active Git directory is missing or invalid"
        );
        self.verify_identity(id)?;
        snapshot(&self.path, verify_objects)
    }

    pub fn verify_identity(&self, id: i64) -> Result<()> {
        if self.layout == RepositoryLayout::Id {
            ensure!(
                read_identity(&self.path)? == Some(id),
                "missing or invalid ID repository identity"
            );
        } else {
            verify_repository_identity(&self.path, id)?;
        }
        Ok(())
    }
}

#[derive(Deserialize, Serialize)]
struct LayoutRecord {
    repository_id: i64,
    #[serde(flatten)]
    state: LayoutState,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub(crate) enum LayoutState {
    Active,
    Moving {
        target: RepositoryLayout,
        namespace: String,
        name: String,
        has_wiki: bool,
    },
}

/// Resolve a catalog entry while holding its repository location lock.
pub fn selected_repository(
    root: &Path,
    id: i64,
    namespace: &str,
    name: &str,
) -> Result<ActiveRepository> {
    let paths = layout_paths(root);
    let layout = match read_state(root, id)? {
        None => {
            let id_path = paths.id_path(id)?;
            ensure!(
                !path_exists(&id_path)? && !path_exists(&wiki_sibling(&id_path)?)?,
                "ID storage exists without its repository layout record"
            );
            RepositoryLayout::Slug
        }
        Some(LayoutState::Active) => RepositoryLayout::Id,
        Some(LayoutState::Moving { .. }) => {
            anyhow::bail!("repository layout change requires recovery")
        }
    };
    let path = match layout {
        RepositoryLayout::Slug => paths.legacy_path(namespace, name)?,
        RepositoryLayout::Id => paths.id_path(id)?,
    };
    Ok(ActiveRepository { path, layout })
}

/// Move the authoritative Git directory and its Wiki while holding the exclusive
/// merge queue and repository location locks. All writers must be offline.
pub fn change_repository_layout(
    root: &Path,
    id: i64,
    namespace: &str,
    name: &str,
    target: RepositoryLayout,
) -> Result<ActiveRepository> {
    let root = root
        .canonicalize()
        .context("resolve repository storage root")?;
    ensure!(
        !repository_transfer_pending(&root, id)?,
        "repository transfer requires recovery"
    );
    ensure!(
        !crate::publication::repository_publication_pending(&root, id)?,
        "repository publication requires recovery"
    );
    let layout = layout_paths(&root);
    let slug = layout.legacy_path(namespace, name)?;
    let by_id = layout.id_path(id)?;
    let (source, destination) = match target {
        RepositoryLayout::Id => (&slug, &by_id),
        RepositoryLayout::Slug => (&by_id, &slug),
    };
    ensure!(
        !slug.starts_with(root.join(REPOSITORY_DIRECTORY))
            && !slug.starts_with(root.join(STATE_DIRECTORY))
            && !slug.starts_with(root.join(crate::publication::PENDING_DIRECTORY)),
        "repository slug overlaps a reserved storage directory"
    );

    let state = read_state(&root, id)?;
    if matches!(
        (&state, target),
        (None, RepositoryLayout::Slug) | (Some(LayoutState::Active), RepositoryLayout::Id)
    ) {
        let active = selected_repository(&root, id, namespace, name)?;
        ensure!(
            inspect_repository(&root, &active.path)?,
            "active Git directory is missing or invalid"
        );
        active.verify_identity(id)?;
        return Ok(active);
    }

    inspect_parents(&root, source, false)?;
    inspect_parents(&root, destination, true)?;
    ensure!(
        !deletion_pending(source, id)? && !deletion_pending(destination, id)?,
        "repository deletion requires recovery"
    );
    let source_wiki = wiki_sibling(source)?;
    let destination_wiki = wiki_sibling(destination)?;
    let (has_wiki, write_intent) = match state {
        Some(LayoutState::Moving {
            target: previous,
            namespace: old_namespace,
            name: old_name,
            has_wiki,
        }) => {
            ensure!(
                old_namespace == namespace && old_name == name,
                "unfinished layout change belongs to a different repository slug"
            );
            (has_wiki, previous != target)
        }
        _ => {
            ensure!(
                !path_exists(destination)? && !path_exists(&destination_wiki)?,
                "destination Git or Wiki path is occupied"
            );
            ensure!(
                inspect_repository(&root, source)?,
                "source Git directory is missing or invalid"
            );
            if target == RepositoryLayout::Slug {
                ensure!(
                    read_identity(source)? == Some(id),
                    "missing or invalid ID repository identity"
                );
            }
            verify_repository_identity(source, id)?;
            snapshot(source, true)?;
            let has_wiki = path_exists(&source_wiki)?;
            if has_wiki {
                ensure!(
                    inspect_repository(&root, &source_wiki)?,
                    "source Wiki directory is invalid"
                );
                verify_wiki_identity(&source_wiki, id)?;
                snapshot(&source_wiki, true)?;
                stamp_wiki_identity(&source_wiki, id)?;
            }
            stamp_repository_identity(source, id)?;
            (has_wiki, true)
        }
    };

    let move_main = locate_move(&root, source, destination, |path| {
        ensure!(
            read_identity(path)? == Some(id),
            "layout move found a mismatched Git identity"
        );
        Ok(())
    })?;
    let move_wiki = if has_wiki {
        locate_move(&root, &source_wiki, &destination_wiki, |path| {
            verify_wiki_identity(path, id)?;
            ensure!(
                read_wiki_identity(path)? == Some(id),
                "layout move found a mismatched Wiki identity"
            );
            Ok(())
        })?
    } else {
        ensure!(
            !path_exists(&source_wiki)? && !path_exists(&destination_wiki)?,
            "unexpected Wiki directory during layout change"
        );
        false
    };
    if write_intent {
        write_state(
            &root,
            id,
            LayoutState::Moving {
                target,
                namespace: namespace.into(),
                name: name.into(),
                has_wiki,
            },
        )?;
    } else {
        // A previous invocation may have published the record but failed to sync it.
        sync_parent(&state_path(&root, id))?;
    }
    complete_move(source, destination, move_main)?;
    if has_wiki {
        complete_move(&source_wiki, &destination_wiki, move_wiki)?;
    }
    match target {
        RepositoryLayout::Id => write_state(&root, id, LayoutState::Active)?,
        RepositoryLayout::Slug => clear_state(&root, id)?,
    }
    Ok(ActiveRepository {
        path: destination.clone(),
        layout: target,
    })
}

/// Clear an ID placement after the catalog deletion and filesystem cleanup
/// have both completed, while still holding the exclusive location lock.
pub fn remove_deleted_repository_layout(root: &Path, id: i64) -> Result<()> {
    ensure!(
        matches!(read_state(root, id)?, Some(LayoutState::Active)),
        "expected an active ID layout"
    );
    let path = layout_paths(root).id_path(id)?;
    inspect_parents(root, &path, false)?;
    ensure!(
        !path_exists(&path)?
            && !path_exists(&wiki_sibling(&path)?)?
            && !deletion_pending(&path, id)?,
        "deleted repository still has files"
    );
    sync_parent(&path)?;
    clear_state(root, id)
}

fn clear_state(root: &Path, id: i64) -> Result<()> {
    let path = state_path(root, id);
    fs::remove_file(&path)?;
    sync_parent(&path)
}

fn locate_move(
    root: &Path,
    source: &Path,
    destination: &Path,
    verify: impl FnOnce(&Path) -> Result<()>,
) -> Result<bool> {
    let (path, should_move) = match (path_exists(source)?, path_exists(destination)?) {
        (true, false) => (source, true),
        (false, true) => (destination, false),
        _ => anyhow::bail!(
            "layout change requires exactly one directory at {} or {}",
            source.display(),
            destination.display()
        ),
    };
    #[cfg(unix)]
    if should_move {
        use std::os::unix::fs::MetadataExt;
        let source_device = fs::symlink_metadata(source)?.dev();
        let target_device = fs::metadata(
            destination
                .parent()
                .context("layout destination parent is missing")?,
        )?
        .dev();
        ensure!(
            source_device == target_device,
            "repository layout change requires both paths on the same filesystem"
        );
    }
    ensure!(
        inspect_repository(root, path)?,
        "invalid Git directory at {}",
        path.display()
    );
    verify(path)?;
    Ok(should_move)
}

fn complete_move(source: &Path, destination: &Path, should_move: bool) -> Result<()> {
    if should_move {
        rename_exclusive(source, destination)?;
    }
    sync_parent(destination)?;
    sync_parent(source)
}

pub(crate) fn layout_paths(root: &Path) -> Layout {
    Layout::new(root.to_owned(), root.join(REPOSITORY_DIRECTORY))
}

fn state_path(root: &Path, id: i64) -> PathBuf {
    root.join(STATE_DIRECTORY).join(format!("{id}.json"))
}

pub(crate) fn read_state(root: &Path, id: i64) -> Result<Option<LayoutState>> {
    ensure!(id > 0, "invalid repository layout ID");
    let path = state_path(root, id);
    let directory = path
        .parent()
        .context("layout record directory is missing")?;
    match fs::symlink_metadata(directory) {
        Ok(metadata) => ensure!(metadata.is_dir(), "invalid layout record directory"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("inspect layout record directory"),
    }
    let mut options: OpenOptions = crate::nofollow_options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.read(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open repository layout record"),
    };
    ensure!(
        file.metadata()?.is_file(),
        "invalid repository layout record"
    );
    let mut bytes = Vec::new();
    file.take(MAX_RECORD_SIZE + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_RECORD_SIZE,
        "repository layout record is too large"
    );
    let record: LayoutRecord =
        serde_json::from_slice(&bytes).context("decode repository layout record")?;
    ensure!(
        record.repository_id == id,
        "repository layout record has the wrong ID"
    );
    Ok(Some(record.state))
}

fn write_state(root: &Path, id: i64, state: LayoutState) -> Result<()> {
    publish_state(root, id, state, true)
}

pub(crate) fn publish_new_active_state(root: &Path, id: i64) -> Result<()> {
    publish_state(root, id, LayoutState::Active, false)
}

pub(crate) fn clear_uncommitted_active_state(root: &Path, id: i64) -> Result<()> {
    match read_state(root, id)? {
        Some(LayoutState::Active) => clear_state(root, id),
        Some(LayoutState::Moving { .. }) => {
            anyhow::bail!("repository layout change requires recovery")
        }
        None => {
            let path = state_path(root, id);
            if path_exists(&root.join(STATE_DIRECTORY))? {
                sync_parent(&path)?;
            }
            Ok(())
        }
    }
}

fn publish_state(root: &Path, id: i64, state: LayoutState, replace: bool) -> Result<()> {
    let directory = root.join(STATE_DIRECTORY);
    create_private_dir(&directory)?;
    sync_parent(&directory)?;
    let path = state_path(root, id);
    let mut file = tempfile::NamedTempFile::new_in(directory)?;
    let bytes = serde_json::to_vec(&LayoutRecord {
        repository_id: id,
        state,
    })?;
    ensure!(
        bytes.len() as u64 <= MAX_RECORD_SIZE,
        "repository layout record is too large"
    );
    file.write_all(&bytes)?;
    file.as_file().sync_all()?;
    if replace {
        file.persist(&path).map_err(|error| error.error)?;
    } else {
        file.persist_noclobber(&path).map_err(|error| error.error)?;
    }
    sync_parent(&path)
}
