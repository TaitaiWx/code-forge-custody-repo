use std::{collections::BTreeMap, fmt, ops::Range, time::Duration};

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

const MAX_FILE_CHANGES: usize = 32;
const MAX_CONTENT_BYTES: usize = 25 << 20;
const FILE_CHANGE_DEADLINE: Duration = Duration::from_secs(45);
static FILE_CHANGES: Semaphore = Semaphore::const_new(2);

#[derive(Clone, Copy)]
pub enum FileChange<'a> {
    Write(&'a str),
    Create(&'a str),
    Update(&'a str),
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

pub struct FileChangeBatch<'a> {
    pub before: &'a str,
    pub changes: Vec<(&'a str, FileChange<'a>)>,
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
            Self::FileUnavailable => "file does not exist",
            Self::FileAlreadyExists => "file already exists",
            Self::EmptyTree => "cannot delete the last file",
            Self::Limit => "file change preparation exceeds its resource limit",
        })
    }
}

impl std::error::Error for FileChangeError {}

pub struct PreparedFileChange {
    candidate: PreparedMergeCandidate,
    files: Vec<(String, String)>,
    message: String,
}

impl PreparedFileChange {
    pub fn oid(&self) -> &str {
        self.candidate.oid()
    }

    /// Scan the complete proposed content and the message used for the commit.
    pub fn scan_content(&self) -> PushSecretScan {
        let files = self
            .files
            .iter()
            .map(|(oid, content)| (oid.as_str(), content.as_bytes()));
        scan_file_commit(files, self.oid(), &self.message)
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
        self.prepare_file_changes(FileChangeBatch {
            before: request.before,
            changes: vec![(request.path, request.edit)],
            author_name: request.author_name,
            author_email: request.author_email,
            message: request.message,
        })
        .await
    }

    /// Stage one commit for all paths against a single immutable parent.
    pub async fn prepare_file_changes(
        &self,
        request: FileChangeBatch<'_>,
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

type Edits<'a> = BTreeMap<&'a str, Edit<'a>>;

enum Edit<'a> {
    File(FileChange<'a>),
    Directory(Edits<'a>),
}

// A path cannot be both a file and a directory, even transiently in a batch.
fn group_changes<'a>(changes: &[(&'a str, FileChange<'a>)]) -> Result<Edits<'a>> {
    if changes.is_empty() {
        return Err(FileChangeError::InvalidPath.into());
    }
    if changes.len() > MAX_FILE_CHANGES {
        return Err(FileChangeError::Limit.into());
    }
    let mut budget = MAX_CONTENT_BYTES;
    let mut root = Edits::new();
    for &(path, edit) in changes {
        if !valid_file_path(path) || path.contains("..") {
            return Err(FileChangeError::InvalidPath.into());
        }
        if !file_path_within_limits(path) {
            return Err(FileChangeError::Limit.into());
        }
        if let FileChange::Write(content)
        | FileChange::Create(content)
        | FileChange::Update(content) = edit
        {
            budget = budget
                .checked_sub(content.len())
                .ok_or(FileChangeError::Limit)?;
        }
        let mut directory = &mut root;
        let mut parts = path.split('/');
        let name = parts.next_back().ok_or(FileChangeError::InvalidPath)?;
        for part in parts {
            let Edit::Directory(children) = directory
                .entry(part)
                .or_insert_with(|| Edit::Directory(Edits::new()))
            else {
                return Err(FileChangeError::PathConflict.into());
            };
            directory = children;
        }
        if directory.insert(name, Edit::File(edit)).is_some() {
            return Err(FileChangeError::PathConflict.into());
        }
    }
    Ok(root)
}

async fn prepare(
    git: &ReadRepository,
    request: FileChangeBatch<'_>,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> Result<PreparedFileChange> {
    let FileChangeBatch {
        before,
        changes,
        author_name,
        author_email,
        message,
    } = request;
    let edits = group_changes(&changes)?;
    if message.contains('\0') {
        return Err(FileChangeError::InvalidMessage.into());
    }
    if message.len() > MAX_MESSAGE_BYTES {
        return Err(FileChangeError::Limit.into());
    }
    ensure!(
        valid_object_id(before) && !zero_oid(before) && exact_commit(git, before).await?,
        "file change source is not an exact commit"
    );
    let delete = changes
        .iter()
        .any(|(_, edit)| matches!(edit, FileChange::Delete));
    let message = if !message.is_empty() {
        message.to_owned()
    } else if let [(path, _)] = changes.as_slice() {
        let verb = if delete { "Delete" } else { "Update" };
        format!("{verb} {path}")
    } else {
        format!("Update {} files", changes.len())
    };
    let author = identity_field(author_name, "forged");
    let email = identity_field(author_email, "forged@localhost");
    let (scratch, quarantine) = new_scratch(git, before.len(), author, email).await?;
    let mut writer = TreeWriter {
        git,
        scratch: &scratch,
        before,
        budget: MAX_TREE_BYTES,
        files: Vec::new(),
    };
    let tree = writer
        .rewrite(Some(format!("{before}^{{tree}}")), edits)
        .await?
        .ok_or(FileChangeError::EmptyTree)?;
    if delete {
        require_remaining_file(git, &scratch, before, &tree).await?;
    }
    let oid = write_file_commit(git, &scratch, before, &tree, &message).await?;
    let candidate = stage_candidate(git, &scratch, quarantine, oid, &[before], permit).await?;
    Ok(PreparedFileChange {
        candidate,
        files: writer.files,
        message,
    })
}

struct TreeWriter<'a> {
    git: &'a ReadRepository,
    scratch: &'a Scratch<'a>,
    before: &'a str,
    budget: usize,
    files: Vec<(String, String)>,
}

impl TreeWriter<'_> {
    // Read and write each affected directory once. All paths share one tree budget.
    async fn rewrite(&mut self, tree: Option<String>, edits: Edits<'_>) -> Result<Option<String>> {
        let mut contents = if let Some(oid) = tree {
            read_object(self.git, "tree", &oid, self.budget)
                .await?
                .context("file change source tree is missing")?
        } else {
            Vec::new()
        };
        self.budget -= contents.len();
        for (name, edit) in edits {
            let name = name.as_bytes();
            let directory = matches!(edit, Edit::Directory(_));
            let delete = matches!(edit, Edit::File(FileChange::Delete));
            let (entry, next_tree) =
                locate_entry(&contents, name, directory, delete, self.before.len() / 2)?;
            let child = match edit {
                Edit::Directory(children) => Box::pin(self.rewrite(next_tree, children)).await?,
                Edit::File(FileChange::Delete) => None,
                Edit::File(FileChange::Create(_))
                    if matches!(entry, EntryLocation::Existing { .. }) =>
                {
                    return Err(FileChangeError::FileAlreadyExists.into());
                }
                Edit::File(FileChange::Update(_)) if matches!(entry, EntryLocation::New(_)) => {
                    return Err(FileChangeError::FileUnavailable.into());
                }
                Edit::File(
                    FileChange::Write(content)
                    | FileChange::Create(content)
                    | FileChange::Update(content),
                ) => {
                    let blob = write_object(
                        self.git,
                        self.scratch,
                        self.before,
                        "blob",
                        content.as_bytes(),
                    )
                    .await?;
                    self.files.push((blob.clone(), content.to_owned()));
                    Some(blob)
                }
            };
            contents = TreeStep {
                contents,
                entry,
                name,
                directory,
            }
            .rewrite(child.as_deref())?;
        }
        if contents.is_empty() {
            return Ok(None);
        }
        Ok(Some(
            write_object(self.git, self.scratch, self.before, "tree", &contents).await?,
        ))
    }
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
    // Empty directories and gitlinks do not count as worktree files.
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RepositoryLayout, lock_repository_for_read, provision_repository};

    #[tokio::test]
    async fn batch_keeps_all_edits_private_and_scans_reused_blobs_and_message() -> Result<()> {
        let root = tempfile::tempdir()?;
        provision_repository(
            root.path().to_owned(),
            "team".into(),
            "docs".into(),
            1,
            RepositoryLayout::Id,
        )
        .await
        .expect("provision repository")
        .complete(true)
        .await?;
        let lock = lock_repository_for_read(root.path(), 1, Duration::from_secs(5)).await?;
        let git = lock
            .open("team", "docs")
            .await?
            .context("missing repository")?;
        let marker = concat!(
            "-----BEGIN OPENSSH ",
            "PRIVATE KEY-----\n",
            "XXXXXXXXXXXXXXXXXXXXXXXX"
        );
        let mut seed = git
            .prepare_initial_commit(
                &[
                    ("docs/a", "old"),
                    ("docs/old/b", "remove"),
                    ("other", marker),
                ],
                "author",
                "author@example.test",
                "Initial",
            )
            .await?;
        seed.promote().await?;
        let scan = async |oid: &str| {
            crate::scan_push_secrets(root.path(), git.as_ref(), None, &[oid.to_owned()]).await
        };
        let fresh = scan(seed.oid()).await;
        assert!(fresh.complete() && fresh.has_findings());
        assert!(
            git.read_output(&["update-ref", "refs/heads/main", seed.oid()])
                .await?
                .0
                .success()
        );
        let existing = scan(seed.oid()).await;
        assert!(existing.complete() && !existing.has_findings());
        assert!(!scan(&"f".repeat(seed.oid().len())).await.complete());

        let staged = git
            .prepare_file_changes(FileChangeBatch {
                before: seed.oid(),
                changes: vec![
                    ("docs/a", FileChange::Update("new")),
                    ("docs/old/b", FileChange::Delete),
                    ("docs/c", FileChange::Create(marker)),
                    ("docs.txt", FileChange::Create("sibling")),
                ],
                author_name: "author",
                author_email: "author@example.test",
                message: marker,
            })
            .await?;
        assert!(git.resolve_commit(staged.oid()).await?.is_none());
        let (status, names) = staged
            .candidate
            .repository()
            .read_output(&["ls-tree", "-r", "--name-only", staged.oid()])
            .await?;
        assert!(status.success());
        assert_eq!(names, b"docs.txt\ndocs/a\ndocs/c\nother\n");
        let scan = staged.scan_content();
        assert!(scan.complete());
        let audit = scan.audit_detail(true)?;
        assert!(!audit.contains("XXXXXXXXXXXXXXXXXXXXXXXX"));
        let audit: serde_json::Value = serde_json::from_str(&audit)?;
        assert_eq!(audit["findings"][0]["kind"], "blob");
        assert_eq!(audit["findings"][1]["kind"], "message");
        Ok(())
    }
}
