use std::{fmt, ops::Range, path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use tokio::{sync::Semaphore, time::timeout};

use crate::{
    MergeCandidateError, PreparedMergeCandidate, PushSecretScan, ReadRepository,
    file_tree::{
        MAX_MESSAGE_BYTES, MAX_TREE_BYTES, TreeEntry, exact_commit, file_path_within_limits,
        read_object, tree_entry_at, valid_file_path, write_file_commit, write_object,
    },
    journal::{valid_object_id, zero_oid},
    merge_candidate::{identity_field, new_scratch, stage_candidate},
    secret_scan::scan_file_commit,
};

const MAX_BLOB_BYTES: usize = 4 << 20;
const SUGGESTION_DEADLINE: Duration = Duration::from_secs(45);
static SUGGESTIONS: Semaphore = Semaphore::const_new(2);

pub struct SuggestionRequest<'a> {
    pub before: &'a str,
    pub reviewed_head: Option<&'a str>,
    pub path: &'a str,
    pub line: i64,
    pub replacement: &'a str,
    pub author_name: &'a str,
    pub author_email: &'a str,
    pub message: &'a str,
}

#[derive(Debug)]
pub enum SuggestionError {
    Busy,
    InvalidPath,
    FileUnavailable,
    NotText,
    LineOutOfRange,
    StaleReview,
    Limit,
}

impl fmt::Display for SuggestionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Busy => "suggestion preparation capacity is in use",
            Self::InvalidPath => "invalid suggestion file path",
            Self::FileUnavailable => "suggestion path is unavailable as a regular file",
            Self::NotText => "suggestions require a UTF-8 text file and replacement",
            Self::LineOutOfRange => "comment line is out of range for current file",
            Self::StaleReview => "reviewed file changed since the comment was made",
            Self::Limit => "suggestion preparation exceeds its resource limit",
        })
    }
}

impl std::error::Error for SuggestionError {}

pub struct PreparedSuggestion {
    candidate: PreparedMergeCandidate,
    blob: String,
    content: Vec<u8>,
    message: String,
}

impl PreparedSuggestion {
    pub fn oid(&self) -> &str {
        self.candidate.oid()
    }

    pub fn quarantine(&self) -> &Path {
        self.candidate.quarantine()
    }

    pub fn repository(&self) -> &ReadRepository {
        self.candidate.repository()
    }

    /// Check the whole edited file even if Git already stores its blob.
    pub fn scan_content(&self) -> PushSecretScan {
        scan_file_commit(
            [(self.blob.as_str(), self.content.as_slice())],
            self.oid(),
            &self.message,
        )
    }

    /// Admit objects after policy checks. Keep the candidate until the ref
    /// transaction finishes so Git keeps its newly installed pack.
    pub async fn promote(&mut self) -> Result<()> {
        self.candidate.promote().await
    }
}

impl ReadRepository {
    /// Prepare a one-parent commit without writing live objects or refs.
    pub async fn prepare_review_suggestion(
        &self,
        request: SuggestionRequest<'_>,
    ) -> Result<PreparedSuggestion> {
        self.require_live_objects()?;
        let permit = SUGGESTIONS
            .try_acquire()
            .map_err(|_| SuggestionError::Busy)?;
        timeout(SUGGESTION_DEADLINE, prepare(self, request, permit))
            .await
            .context("suggestion preparation timed out")?
            .map_err(|error| {
                if matches!(error.downcast_ref(), Some(MergeCandidateError::Limit)) {
                    return SuggestionError::Limit.into();
                }
                error
            })
    }
}

async fn prepare(
    git: &ReadRepository,
    request: SuggestionRequest<'_>,
    permit: tokio::sync::SemaphorePermit<'static>,
) -> Result<PreparedSuggestion> {
    let SuggestionRequest {
        before,
        reviewed_head,
        path,
        line,
        replacement,
        author_name,
        author_email,
        message,
    } = request;
    if !valid_file_path(path) {
        return Err(SuggestionError::InvalidPath.into());
    }
    if !file_path_within_limits(path)
        || replacement.len() > MAX_BLOB_BYTES
        || message.len() > MAX_MESSAGE_BYTES
    {
        return Err(SuggestionError::Limit.into());
    }
    let line = usize::try_from(line)
        .ok()
        .filter(|&line| line > 0)
        .ok_or(SuggestionError::LineOutOfRange)?;
    if replacement.contains('\0') {
        return Err(SuggestionError::NotText.into());
    }
    ensure!(!message.contains('\0'), "invalid suggestion commit message");
    ensure!(
        valid_object_id(before) && !zero_oid(before),
        "invalid suggestion source commit"
    );
    ensure!(
        exact_commit(git, before).await?,
        "suggestion source is not an exact commit"
    );

    let source = file_at(git, before, path).await?;
    if let Some(reviewed) = reviewed_head.filter(|reviewed| !reviewed.eq_ignore_ascii_case(before))
    {
        let source = source.as_ref().ok_or(SuggestionError::StaleReview)?;
        if reviewed.len() != before.len()
            || !valid_object_id(reviewed)
            || zero_oid(reviewed)
            || !exact_commit(git, reviewed).await?
            || !file_at(git, reviewed, path).await?.is_some_and(|file| {
                file.blob == source.blob && file.executable == source.executable
            })
        {
            return Err(SuggestionError::StaleReview.into());
        }
    }

    let source = source.ok_or(SuggestionError::FileUnavailable)?;
    let original = read_object(git, "blob", &source.blob, MAX_BLOB_BYTES)
        .await?
        .ok_or(SuggestionError::FileUnavailable)?;
    let content = replace_line(&original, line, replacement)?;

    let author = identity_field(author_name, "forged");
    let email = identity_field(author_email, "forged@localhost");
    let (scratch, quarantine) = new_scratch(git, before.len(), author, email).await?;
    let blob = write_object(git, &scratch, before, "blob", &content).await?;
    let mut tree = blob.clone();
    // Update only the object ID on this path. Other entries and their modes
    // stay byte-for-byte identical, including empty subtrees and gitlinks.
    for mut step in source.trees.into_iter().rev() {
        hex::decode_to_slice(&tree, &mut step.contents[step.entry])?;
        tree = write_object(git, &scratch, before, "tree", &step.contents).await?;
    }
    let oid = write_file_commit(git, &scratch, before, &tree, message).await?;
    let candidate = stage_candidate(git, &scratch, quarantine, oid, &[before], permit).await?;
    Ok(PreparedSuggestion {
        candidate,
        blob,
        content,
        message: message.to_owned(),
    })
}

struct SourceFile {
    blob: String,
    executable: bool,
    trees: Vec<TreeStep>,
}

struct TreeStep {
    contents: Vec<u8>,
    entry: Range<usize>,
}

async fn file_at(git: &ReadRepository, commit: &str, path: &str) -> Result<Option<SourceFile>> {
    let mut tree = format!("{commit}^{{tree}}");
    let mut trees = Vec::new();
    let mut budget = MAX_TREE_BYTES;
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        let Some(contents) = read_object(git, "tree", &tree, budget).await? else {
            return Ok(None);
        };
        budget -= contents.len();
        let Some(entry) = find_tree_entry(&contents, part.as_bytes(), commit.len() / 2)? else {
            return Ok(None);
        };
        let last = parts.peek().is_none();
        let executable = entry.mode == b"100755";
        if (last && !matches!(entry.mode, b"100644" | b"100755"))
            || (!last && entry.mode != b"40000")
        {
            return Ok(None);
        }
        let entry = entry.oid;
        let oid = hex::encode(&contents[entry.clone()]);
        trees.push(TreeStep { contents, entry });
        if last {
            return Ok(Some(SourceFile {
                blob: oid,
                executable,
                trees,
            }));
        }
        tree = oid;
    }
    Ok(None)
}

fn find_tree_entry<'a>(
    tree: &'a [u8],
    name: &[u8],
    oid_size: usize,
) -> Result<Option<TreeEntry<'a>>> {
    let mut offset = 0;
    while offset < tree.len() {
        let entry = tree_entry_at(tree, offset, oid_size)?;
        if entry.name == name {
            return Ok(Some(entry));
        }
        offset = entry.extent.end;
    }
    Ok(None)
}

fn replace_line(source: &[u8], line: usize, replacement: &str) -> Result<Vec<u8>> {
    if std::str::from_utf8(source).is_err() || source.contains(&0) {
        return Err(SuggestionError::NotText.into());
    }
    // Splitting on LF includes the final empty line and preserves the bytes
    // surrounding the edit, consistent with the existing suggestion API.
    let mut lines = source.split(|&byte| byte == b'\n');
    let start = lines
        .by_ref()
        .take(line - 1)
        .map(|item| item.len() + 1)
        .sum::<usize>();
    let old = lines.next().ok_or(SuggestionError::LineOutOfRange)?;
    let size = source.len() - old.len() + replacement.len();
    if size > MAX_BLOB_BYTES {
        return Err(SuggestionError::Limit.into());
    }
    let mut content = Vec::with_capacity(size);
    content.extend_from_slice(&source[..start]);
    content.extend_from_slice(replacement.as_bytes());
    content.extend_from_slice(&source[start + old.len()..]);
    Ok(content)
}
