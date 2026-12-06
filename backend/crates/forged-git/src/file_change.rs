use std::{fmt, ops::Range, time::Duration};

use anyhow::{Context, Result, ensure};
use tokio::{sync::Semaphore, time::timeout};

use crate::{
    MergeCandidateError, PreparedMergeCandidate, PushSecretScan, ReadRepository,
    file_tree::{
        MAX_MESSAGE_BYTES, MAX_TREE_BYTES, exact_commit, file_path_within_limits, read_object,
        tree_entry_at, valid_file_path, write_file_commit, write_object,
    },
    journal::{valid_object_id, zero_oid},
    merge_candidate::{Scratch, identity_field, new_scratch, stage_candidate},
    secret_scan::scan_file_commit,
};

const MAX_CONTENT_BYTES: usize = 25 << 20;
const FILE_CHANGE_DEADLINE: Duration = Duration::from_secs(45);
static FILE_CHANGES: Semaphore = Semaphore::const_new(2);

#[derive(Clone, Copy)]
pub enum FileChange<'a> {
    Write(&'a str),
    Create(&'a str),
    Delete,
}

pub struct FileChangeRequest<'a> {
    pub before: &'a str,
    pub path: &'a str,
    pub edit: FileChange<'a>,
    pub author_name: &'a str,
    pub author_email: &'a str,
    pub message: &'a str,
}

#[derive(Debug)]
pub enum FileChangeError {
    Busy,
    InvalidPath,
    InvalidMessage,
    PathConflict,
    FileUnavailable,
    FileAlreadyExists,
    EmptyTree,
    Limit,
}

impl fmt::Display for FileChangeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "file change preparation capacity is in use",
            Self::InvalidPath => "invalid path",
            Self::InvalidMessage => "invalid commit message",
            Self::PathConflict => "file path conflicts with an existing tree entry",
            Self::FileUnavailable => "file to delete does not exist",
            Self::FileAlreadyExists => "file already exists",
            Self::EmptyTree => "cannot delete the last file",
            Self::Limit => "file change preparation exceeds its resource limit",
        })
    }
}

impl std::error::Error for FileChangeError {}

pub struct PreparedFileChange {
    candidate: PreparedMergeCandidate,
    file: Option<(String, String)>,
    message: String,
}

impl PreparedFileChange {
    pub fn oid(&self) -> &str {
        self.candidate.oid()
    }

    /// Scan the complete proposed content and the message used for the commit.
    pub fn scan_content(&self) -> PushSecretScan {
        let file = self
            .file
            .as_ref()
            .map(|(oid, content)| (oid.as_str(), content.as_bytes()));
        scan_file_commit(file, self.oid(), &self.message)
    }

    /// Keep the candidate until its reference transaction has finished.
    pub async fn promote(&mut self) -> Result<()> {
        self.candidate.promote().await
    }
}

impl ReadRepository {
    /// Prepare a one-parent file change in quarantine from a fixed commit.
    pub async fn prepare_file_change(
        &self,
        request: FileChangeRequest<'_>,
    ) -> Result<PreparedFileChange> {
        self.require_live_objects()?;
        let permit = FILE_CHANGES
            .try_acquire()
            .map_err(|_| FileChangeError::Busy)?;
        timeout(FILE_CHANGE_DEADLINE, prepare(self, request, permit))
            .await
            .context("file change preparation timed out")?
            .map_err(|error| {
                if matches!(error.downcast_ref(), Some(MergeCandidateError::Limit)) {
                    return FileChangeError::Limit.into();
                }
                error
            })
    }
}

async fn prepare(
    git: &ReadRepository,
    request: FileChangeRequest<'_>,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> Result<PreparedFileChange> {
    let FileChangeRequest {
        before,
        path,
        edit,
        author_name,
        author_email,
        message,
    } = request;
    if !valid_file_path(path) || path.contains("..") {
        return Err(FileChangeError::InvalidPath.into());
    }
    if message.contains('\0') {
        return Err(FileChangeError::InvalidMessage.into());
    }
    if !file_path_within_limits(path)
        || message.len() > MAX_MESSAGE_BYTES
        || matches!(edit, FileChange::Write(content) | FileChange::Create(content) if content.len() > MAX_CONTENT_BYTES)
    {
        return Err(FileChangeError::Limit.into());
    }
    ensure!(
        valid_object_id(before) && !zero_oid(before) && exact_commit(git, before).await?,
        "file change source is not an exact commit"
    );
    let delete = matches!(edit, FileChange::Delete);
    let message = if message.is_empty() {
        let verb = if delete { "Delete" } else { "Update" };
        format!("{verb} {path}")
    } else {
        message.to_owned()
    };
    let trees = read_path(git, before, path, delete).await?;
    if matches!(edit, FileChange::Create(_))
        && trees
            .last()
            .is_some_and(|step| matches!(step.entry, EntryLocation::Existing { .. }))
    {
        return Err(FileChangeError::FileAlreadyExists.into());
    }
    let author = identity_field(author_name, "forged");
    let email = identity_field(author_email, "forged@localhost");
    let (scratch, quarantine) = new_scratch(git, before.len(), author, email).await?;
    let file = match edit {
        FileChange::Write(content) | FileChange::Create(content) => {
            let blob = write_object(git, &scratch, before, "blob", content.as_bytes()).await?;
            Some((blob, content.to_owned()))
        }
        FileChange::Delete => None,
    };
    let mut child = file.as_ref().map(|(blob, _)| blob.clone());
    for step in trees.into_iter().rev() {
        let contents = step.rewrite(child.as_deref())?;
        // Remove the edited directory when the deletion leaves it empty.
        child = if contents.is_empty() {
            None
        } else {
            Some(write_object(git, &scratch, before, "tree", &contents).await?)
        };
    }
    let tree = child.ok_or(FileChangeError::EmptyTree)?;
    if delete {
        require_remaining_file(git, &scratch, before, &tree).await?;
    }
    let oid = write_file_commit(git, &scratch, before, &tree, &message).await?;
    let candidate = stage_candidate(git, &scratch, quarantine, oid, &[before], permit).await?;
    Ok(PreparedFileChange {
        candidate,
        file,
        message,
    })
}

enum EntryLocation {
    Existing {
        extent: Range<usize>,
        oid: Range<usize>,
    },
    New(usize),
}

struct TreeStep<'a> {
    contents: Vec<u8>,
    entry: EntryLocation,
    name: &'a [u8],
    directory: bool,
}

impl TreeStep<'_> {
    fn rewrite(mut self, child: Option<&str>) -> Result<Vec<u8>> {
        match self.entry {
            EntryLocation::Existing { extent, oid } => {
                if let Some(child) = child {
                    hex::decode_to_slice(child, &mut self.contents[oid])?;
                } else {
                    drop(self.contents.drain(extent));
                }
            }
            EntryLocation::New(offset) => {
                let child = child.context("missing object for new tree entry")?;
                let mode = if self.directory { "40000" } else { "100644" };
                let raw_oid = hex::decode(child)?;
                let mut entry =
                    Vec::with_capacity(mode.len() + self.name.len() + raw_oid.len() + 2);
                entry.extend_from_slice(mode.as_bytes());
                entry.push(b' ');
                entry.extend_from_slice(self.name);
                entry.push(0);
                entry.extend_from_slice(&raw_oid);
                drop(self.contents.splice(offset..offset, entry));
            }
        }
        Ok(self.contents)
    }
}

async fn read_path<'a>(
    git: &ReadRepository,
    before: &str,
    path: &'a str,
    delete: bool,
) -> Result<Vec<TreeStep<'a>>> {
    let mut tree = Some(format!("{before}^{{tree}}"));
    let mut budget = MAX_TREE_BYTES;
    let mut trees = Vec::new();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let directory = parts.peek().is_some();
        let name = part.as_bytes();
        let contents = if let Some(oid) = tree {
            read_object(git, "tree", &oid, budget)
                .await?
                .context("file change source tree is missing")?
        } else {
            Vec::new()
        };
        budget -= contents.len();
        let (entry, next_tree) =
            locate_entry(&contents, name, directory, delete, before.len() / 2)?;
        trees.push(TreeStep {
            contents,
            entry,
            name,
            directory,
        });
        tree = next_tree;
    }
    Ok(trees)
}

fn locate_entry(
    tree: &[u8],
    name: &[u8],
    directory: bool,
    delete: bool,
    oid_size: usize,
) -> Result<(EntryLocation, Option<String>)> {
    let mut offset = 0;
    let mut insertion = None;
    while offset < tree.len() {
        let entry = tree_entry_at(tree, offset, oid_size)?;
        let entry_is_tree = entry.mode == b"40000";
        if entry.name == name {
            let valid = if directory {
                entry_is_tree
            } else {
                matches!(entry.mode, b"100644" | b"100755" | b"100664")
                    || (delete && entry.mode == b"120000")
            };
            if !valid {
                return Err(FileChangeError::PathConflict.into());
            }
            let next_tree = directory.then(|| hex::encode(&tree[entry.oid.clone()]));
            return Ok((
                EntryLocation::Existing {
                    extent: entry.extent,
                    oid: entry.oid,
                },
                next_tree,
            ));
        }
        // Git orders directories as if their name ended with a slash.
        if insertion.is_none()
            && name
                .iter()
                .copied()
                .chain(directory.then_some(b'/'))
                .cmp(
                    entry
                        .name
                        .iter()
                        .copied()
                        .chain(entry_is_tree.then_some(b'/')),
                )
                .is_lt()
        {
            insertion = Some(offset);
        }
        offset = entry.extent.end;
    }
    if delete {
        return Err(FileChangeError::FileUnavailable.into());
    }
    Ok((EntryLocation::New(insertion.unwrap_or(offset)), None))
}

async fn require_remaining_file(
    git: &ReadRepository,
    scratch: &Scratch<'_>,
    before: &str,
    tree: &str,
) -> Result<()> {
    let empty = write_object(git, scratch, before, "tree", &[]).await?;
    // Empty directories and gitlinks do not count as files in Go's worktree.
    let (status, _) = scratch
        .run(
            git,
            &[
                "diff-tree",
                "-r",
                "--quiet",
                "--no-ext-diff",
                "--ignore-submodules=all",
                &empty,
                tree,
                "--",
            ],
            None,
        )
        .await?;
    match status.code() {
        Some(0) => Err(FileChangeError::EmptyTree.into()),
        Some(1) => Ok(()),
        _ => anyhow::bail!("could not check the remaining files"),
    }
}
