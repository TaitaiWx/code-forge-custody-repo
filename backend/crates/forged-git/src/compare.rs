use std::{collections::HashMap, fmt, process::ExitStatus, time::Duration};

use anyhow::{Context, Result, ensure};
use serde::Serialize;
use tokio::{io::AsyncReadExt, sync::Semaphore, time::timeout};

use crate::{Commit, ReadRepository, read_process::literal_ref};

const MAX_REF_LENGTH: usize = 1024;
const MAX_RAW_BYTES: usize = 4 * 1024 * 1024;
const MAX_PATCH_BYTES: usize = 16 * 1024 * 1024;
pub(crate) const MAX_LOG_BYTES: usize = 4 * 1024 * 1024;
pub(crate) const COMMIT_LOG_FORMAT: &str = "--format=tformat:%H%x00%an%x00%ae%x00%at%x00%B";
pub(crate) const MAX_COMMIT_BYTES: usize = 1024 * 1024;
const MAX_COMMITS: usize = 10_000;
const MAX_FILES: usize = 8192;
pub(crate) const COMPARE_TIMEOUT: Duration = Duration::from_secs(30);
const REF_TIMEOUT: Duration = Duration::from_secs(5);
pub(crate) static COMPARE_SLOTS: Semaphore = Semaphore::const_new(4);

#[derive(Clone, Copy)]
pub enum CompareMode {
    Repository,
    Snapshot,
    PullRequest { source_repo_id: Option<i64> },
}

#[derive(Debug)]
pub enum CompareError {
    InvalidRef,
    RefNotFound,
    TooLarge,
    Busy,
    TimedOut,
}

impl fmt::Display for CompareError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        output.write_str(match self {
            Self::InvalidRef => "invalid comparison ref",
            Self::RefNotFound => "comparison ref not found",
            Self::TooLarge => "comparison exceeds the response limit",
            Self::Busy => "comparison capacity is in use",
            Self::TimedOut => "comparison timed out",
        })
    }
}

impl std::error::Error for CompareError {}

#[derive(Serialize)]
pub struct CommitDiff {
    base: String,
    head: String,
    base_sha: String,
    head_sha: String,
    #[serde(skip)]
    target_tip: String,
    ahead: usize,
    behind: usize,
    commits: Vec<Commit>,
    files: Vec<ComparedFile>,
}

impl CommitDiff {
    pub fn tips(&self) -> (&str, &str) {
        (&self.target_tip, &self.head_sha)
    }

    pub fn file_patches(&self) -> impl Iterator<Item = (&str, &str, &str)> {
        self.files
            .iter()
            .map(|file| (file.from.as_str(), file.to.as_str(), file.patch.as_str()))
    }
}

#[derive(Serialize)]
pub struct CommitDetail {
    commit: Commit,
    parents: Vec<String>,
    files: Vec<ComparedFile>,
}

#[derive(Serialize)]
struct ComparedFile {
    from: String,
    to: String,
    action: &'static str,
    patch: String,
    old_hash: String,
    new_hash: String,
}

pub(crate) const PULL_REFS: &str = "refs/forged/pulls/";

pub(crate) fn pull_refs(id: i64) -> [String; 2] {
    [
        format!("{PULL_REFS}{id}/base"),
        format!("{PULL_REFS}{id}/head"),
    ]
}

impl ReadRepository {
    /// Resolve the exact head of a local branch, with no tag or revision fallback.
    pub async fn resolve_branch_commit(&self, name: &str) -> Result<Option<String>> {
        let name = name.strip_prefix("refs/heads/").unwrap_or(name);
        if !valid_branch_name(name) {
            return Err(CompareError::InvalidRef.into());
        }
        self.resolve_stored_branch_commit(name).await
    }

    /// Resolve a stored short name literally, including historical names beginning with `refs/`.
    pub async fn resolve_stored_branch_commit(&self, name: &str) -> Result<Option<String>> {
        let reference = stored_branch_ref(name).ok_or(CompareError::InvalidRef)?;
        timeout(REF_TIMEOUT, self.resolve_direct_commit(&reference))
            .await
            .map_err(|_| CompareError::TimedOut)?
    }

    /// Read two literal, direct branch tips in one bounded Git process.
    pub async fn branch_tips(&self, source: &str, target: &str) -> Result<Option<[String; 2]>> {
        let source = stored_branch_ref(source).ok_or(CompareError::InvalidRef)?;
        let target = stored_branch_ref(target).ok_or(CompareError::InvalidRef)?;
        self.ref_tips(source, target).await
    }

    pub async fn merged_pull_tips(&self, id: i64) -> Result<Option<[String; 2]>> {
        let [base, head] = pull_refs(id);
        self.ref_tips(base, head).await
    }

    async fn ref_tips(&self, source: String, target: String) -> Result<Option<[String; 2]>> {
        let args = [
            "for-each-ref",
            "--count=2",
            "--format=%(refname)%00%(objecttype)%00%(objectname)%00%(symref)",
            "--",
            &source,
            &target,
        ];
        let (status, output) = timeout(REF_TIMEOUT, self.compare_output(&args, 8192))
            .await
            .map_err(|_| CompareError::TimedOut)??;
        ensure!(status.success(), "could not read pull request branches");
        let mut tips = [None, None];
        for line in std::str::from_utf8(&output)?.lines() {
            let mut fields = line.split('\0');
            let name = fields.next().unwrap_or_default();
            let index = if name == source {
                0
            } else if name == target {
                1
            } else {
                // A pattern can also match descendants of a missing branch.
                continue;
            };
            if fields.next() != Some("commit") {
                return Ok(None);
            }
            let oid = fields.next().context("missing branch object ID")?;
            if fields.next() != Some("") || !valid_oid(oid, oid.len()) {
                return Ok(None);
            }
            tips[index] = Some(oid.to_owned());
        }
        let [head, base] = tips;
        Ok(head.zip(base).map(|(head, base)| [head, base]))
    }

    /// A fork snapshot is only valid when its ref belongs to the PR's recorded fork.
    pub async fn resolve_pull_request_head(
        &self,
        source: &str,
        source_repo_id: Option<i64>,
    ) -> Result<Option<String>> {
        if let Some(id) = source_repo_id {
            if fork_snapshot_branch(source, id).is_none() {
                return Err(CompareError::InvalidRef.into());
            }
            return timeout(REF_TIMEOUT, self.resolve_direct_commit(source))
                .await
                .map_err(|_| CompareError::TimedOut)?;
        }
        if source.starts_with("refs/forks/") {
            return Err(CompareError::InvalidRef.into());
        }
        self.resolve_stored_branch_commit(source).await
    }

    /// Resolve a persisted PR head for display, including historical source refs.
    pub async fn resolve_pull_request_comparison_head(
        &self,
        source: &str,
        source_repo_id: Option<i64>,
    ) -> Result<Option<String>> {
        if source_repo_id.is_some() {
            return self.resolve_pull_request_head(source, source_repo_id).await;
        }
        if source.starts_with("refs/forks/") {
            // Hard-deleting a fork clears the foreign key, but a persisted PR
            // can still display the approved snapshot stored in the target repo.
            let id = historical_fork_repo_id(source)
                .filter(|id| *id != self.id)
                .ok_or(CompareError::InvalidRef)?;
            return self.resolve_pull_request_head(source, Some(id)).await;
        }
        self.resolve_stored_comparison(source).await
    }

    async fn resolve_direct_commit(&self, reference: &str) -> Result<Option<String>> {
        let Some(object) = self.direct_ref_object_id(reference).await? else {
            return Ok(None);
        };
        let commit = self.resolve_candidate(&object).await?;
        Ok(commit.filter(|commit| *commit == object))
    }

    pub async fn compare_pull_request(
        &self,
        base: &str,
        head: &str,
        source_repo_id: Option<i64>,
    ) -> Result<CommitDiff> {
        self.compare_refs(base, head, CompareMode::PullRequest { source_repo_id })
            .await
    }

    pub async fn compare_refs(
        &self,
        base: &str,
        head: &str,
        mode: CompareMode,
    ) -> Result<CommitDiff> {
        let _slot = COMPARE_SLOTS
            .try_acquire()
            .map_err(|_| CompareError::Busy)?;
        timeout(COMPARE_TIMEOUT, self.compare_resolved(base, head, mode))
            .await
            .map_err(|_| CompareError::TimedOut)?
    }

    pub async fn commit_detail(&self, reference: &str) -> Result<CommitDetail> {
        let _slot = COMPARE_SLOTS
            .try_acquire()
            .map_err(|_| CompareError::Busy)?;
        timeout(COMPARE_TIMEOUT, self.read_commit_detail(reference))
            .await
            .map_err(|_| CompareError::TimedOut)?
    }

    async fn read_commit_detail(&self, reference: &str) -> Result<CommitDetail> {
        let hash = self
            .resolve_compare_ref(reference)
            .await?
            .ok_or(CompareError::RefNotFound)?;
        let raw = self.read_commit_bytes(&hash).await?;
        let (commit, parents) = Commit::decode(hash.clone(), &raw)?;
        let base = match parents.first() {
            Some(parent) => parent,
            None => empty_tree(hash.len())?,
        };
        let files = self.compare_files(base, &hash).await?;
        Ok(CommitDetail {
            commit,
            parents,
            files,
        })
    }

    pub(crate) async fn read_commit_bytes(&self, hash: &str) -> Result<Vec<u8>> {
        let (status, raw) = self
            .compare_output(
                &["--no-replace-objects", "cat-file", "commit", hash],
                MAX_COMMIT_BYTES,
            )
            .await?;
        if !status.success() {
            return Err(CompareError::RefNotFound.into());
        }
        Ok(raw)
    }

    async fn compare_resolved(
        &self,
        base: &str,
        head: &str,
        mode: CompareMode,
    ) -> Result<CommitDiff> {
        if matches!(mode, CompareMode::Snapshot)
            && (!valid_oid(base, base.len()) || !valid_oid(head, base.len()))
        {
            return Err(CompareError::InvalidRef.into());
        }
        let head_commit = async {
            match mode {
                CompareMode::PullRequest { source_repo_id } => {
                    self.resolve_pull_request_comparison_head(head, source_repo_id)
                        .await
                }
                CompareMode::Snapshot => Ok(Some(head.to_owned())),
                CompareMode::Repository => self.resolve_compare_ref(head).await,
            }
        };
        let base_commit = async {
            match mode {
                CompareMode::PullRequest { .. } => self.resolve_stored_comparison(base).await,
                CompareMode::Snapshot => Ok(Some(base.to_owned())),
                CompareMode::Repository => self.resolve_compare_ref(base).await,
            }
        };
        let (base_commit, head_commit) = tokio::try_join!(base_commit, head_commit)?;
        let base_commit = base_commit.ok_or(CompareError::RefNotFound)?;
        let head_commit = head_commit.ok_or(CompareError::RefNotFound)?;
        let range = format!("{base_commit}...{head_commit}");
        let merge_base_args = ["merge-base", &base_commit, &head_commit];
        let count_args = ["rev-list", "--left-right", "--count", &range, "--"];
        let merge_base = self.compare_output(&merge_base_args, 256);
        let counts = self.compare_output(&count_args, 256);
        let ((base_status, base_output), (counts_status, counts_output)) =
            tokio::try_join!(merge_base, counts)?;
        ensure!(
            counts_status.success(),
            "could not count comparison commits"
        );
        let mut counts = std::str::from_utf8(&counts_output)?.split_ascii_whitespace();
        let behind = counts
            .next()
            .context("missing behind count")?
            .parse::<usize>()?;
        let ahead = counts
            .next()
            .context("missing ahead count")?
            .parse::<usize>()?;
        if ahead > MAX_COMMITS {
            return Err(CompareError::TooLarge.into());
        }

        let base_sha = if base_status.code() == Some(1) && base_output.is_empty() {
            String::new()
        } else {
            ensure!(
                base_status.success(),
                "could not find comparison merge base"
            );
            let sha = std::str::from_utf8(&base_output)?.trim_end();
            ensure!(
                valid_oid(sha, head_commit.len()),
                "invalid merge base object ID"
            );
            sha.to_owned()
        };
        let tree = if base_sha.is_empty() {
            empty_tree(head_commit.len())?
        } else {
            &base_sha
        };
        let (commits, files) = tokio::try_join!(
            self.compare_commits(&base_commit, &head_commit),
            self.compare_files(tree, &head_commit),
        )?;
        Ok(CommitDiff {
            base: base.to_owned(),
            head: head.to_owned(),
            base_sha,
            head_sha: head_commit,
            target_tip: base_commit,
            ahead,
            behind,
            commits,
            files,
        })
    }

    async fn resolve_stored_comparison(&self, reference: &str) -> Result<Option<String>> {
        if reference.starts_with("refs/") {
            if let Some(commit) = self.resolve_stored_branch_commit(reference).await? {
                return Ok(Some(commit));
            }
            return self
                .resolve_compare_ref(&format!("refs/tags/{reference}"))
                .await;
        }
        // Historically PR comparisons also accepted tags, commits, and HEAD.
        // Only reading a comparison uses the generic revision fallback.
        self.resolve_compare_ref(reference).await
    }

    pub(crate) async fn resolve_compare_ref(&self, reference: &str) -> Result<Option<String>> {
        if reference.is_empty()
            || reference.len() > MAX_REF_LENGTH
            || !literal_ref(reference)
            || (reference.starts_with("refs/")
                && !reference.starts_with("refs/heads/")
                && !reference.starts_with("refs/tags/"))
        {
            return Err(CompareError::InvalidRef.into());
        }
        timeout(REF_TIMEOUT, self.resolve_commit(reference))
            .await
            .map_err(|_| CompareError::TimedOut)?
    }

    async fn compare_commits(&self, base: &str, head: &str) -> Result<Vec<Commit>> {
        let range = format!("{base}..{head}");
        let count = format!("--max-count={}", MAX_COMMITS + 1);
        let (status, output) = self
            .compare_output(
                &[
                    "log",
                    "--no-show-signature",
                    "--encoding=UTF-8",
                    "--date-order",
                    "-z",
                    COMMIT_LOG_FORMAT,
                    &count,
                    &range,
                    "--",
                ],
                MAX_LOG_BYTES,
            )
            .await?;
        ensure!(status.success(), "could not read comparison commits");
        decode_commits(&output, head.len())
    }

    async fn compare_files(&self, base: &str, head: &str) -> Result<Vec<ComparedFile>> {
        let common = [
            "-c",
            "core.quotePath=true",
            "diff",
            "--no-color",
            "--no-ext-diff",
            "--no-textconv",
            "--no-renames",
            "--no-relative",
            "--ignore-submodules=none",
            "--submodule=short",
            "-O/dev/null",
        ];
        let mut raw_args = common.to_vec();
        raw_args.extend(["--raw", "-z", "--no-abbrev", base, head, "--"]);
        let mut patch_args = common.to_vec();
        patch_args.extend([
            "--patch",
            "--full-index",
            "--diff-algorithm=myers",
            "--src-prefix=a/",
            "--dst-prefix=b/",
            "--line-prefix=",
            "--output-indicator-new=+",
            "--output-indicator-old=-",
            "--output-indicator-context= ",
            "--unified=3",
            base,
            head,
            "--",
        ]);
        let ((raw_status, raw), (patch_status, patch)) = tokio::try_join!(
            self.compare_output(&raw_args, MAX_RAW_BYTES),
            self.compare_output(&patch_args, MAX_PATCH_BYTES),
        )?;
        ensure!(
            raw_status.success() && patch_status.success(),
            "could not read comparison changes"
        );
        decode_files(&raw, &patch, head.len())
    }

    pub(crate) async fn compare_output(
        &self,
        args: &[&str],
        limit: usize,
    ) -> Result<(ExitStatus, Vec<u8>)> {
        let mut child = self.spawn_read(args)?;
        let mut output = Vec::new();
        child
            .take_stdout()
            .context("Git comparison stdout unavailable")?
            .take(limit as u64 + 1)
            .read_to_end(&mut output)
            .await?;
        if output.len() > limit {
            return Err(CompareError::TooLarge.into());
        }
        Ok((child.wait().await?, output))
    }
}

/// Extract the branch name from a PR-specific or shared per-fork snapshot ref.
pub fn fork_snapshot_branch(reference: &str, source_repo_id: i64) -> Option<&str> {
    if source_repo_id <= 0 || reference.len() > MAX_REF_LENGTH || !literal_ref(reference) {
        return None;
    }
    let branch =
        if let Some(rest) = reference.strip_prefix(&format!("refs/forks/pr/{source_repo_id}/")) {
            rest.split_once('/')?.1
        } else {
            reference.strip_prefix(&format!("refs/forks/{source_repo_id}/"))?
        };
    valid_branch_name(branch).then_some(branch)
}

fn historical_fork_repo_id(reference: &str) -> Option<i64> {
    let rest = reference.strip_prefix("refs/forks/")?;
    let rest = rest.strip_prefix("pr/").unwrap_or(rest);
    let (id, _) = rest.split_once('/')?;
    let id = id.parse().ok()?;
    fork_snapshot_branch(reference, id).map(|_| id)
}

pub fn valid_branch_name(name: &str) -> bool {
    !name.starts_with("refs/") && valid_stored_branch_name(name)
}

pub fn valid_stored_branch_name(name: &str) -> bool {
    name.len() <= MAX_REF_LENGTH && !name.starts_with('-') && name != "@" && literal_ref(name)
}

pub(crate) fn stored_branch_ref(name: &str) -> Option<String> {
    valid_stored_branch_name(name).then(|| format!("refs/heads/{name}"))
}

fn valid_oid(oid: &str, length: usize) -> bool {
    matches!(length, 40 | 64)
        && oid.len() == length
        && oid.bytes().all(|byte| byte.is_ascii_hexdigit())
}

fn empty_tree(length: usize) -> Result<&'static str> {
    match length {
        40 => Ok("4b825dc642cb6eb9a060e54bf8d69288fbee4904"),
        64 => Ok("6ef19b41225c5369f1c104d45d8d85efa9b057b53b14b4b9b939dd74decc5321"),
        _ => anyhow::bail!("unsupported Git object format"),
    }
}

pub(crate) fn decode_commits(output: &[u8], oid_length: usize) -> Result<Vec<Commit>> {
    if output.is_empty() {
        return Ok(Vec::new());
    }
    let mut fields = output
        .strip_suffix(b"\0")
        .context("incomplete comparison commits")?
        .split(|byte| *byte == 0);
    let mut commits = Vec::new();
    while let Some(hash) = fields.next() {
        if commits.len() == MAX_COMMITS {
            return Err(CompareError::TooLarge.into());
        }
        let hash = std::str::from_utf8(hash)?;
        ensure!(
            valid_oid(hash, oid_length),
            "invalid comparison commit object ID"
        );
        let author =
            String::from_utf8_lossy(fields.next().context("missing commit author")?).into_owned();
        let email =
            String::from_utf8_lossy(fields.next().context("missing commit email")?).into_owned();
        let seconds =
            std::str::from_utf8(fields.next().context("missing commit timestamp")?)?.parse()?;
        let message = String::from_utf8_lossy(fields.next().context("missing commit message")?);
        commits.push(Commit::from_metadata(
            hash.into(),
            author,
            email,
            Some(seconds),
            &message,
        )?);
    }
    Ok(commits)
}

fn decode_files(raw: &[u8], patch: &[u8], oid_length: usize) -> Result<Vec<ComparedFile>> {
    if raw.is_empty() {
        ensure!(
            patch.is_empty(),
            "comparison patch does not match changed files"
        );
        return Ok(Vec::new());
    }
    let raw = raw
        .strip_suffix(b"\0")
        .context("incomplete comparison paths")?;
    let mut entries = raw.split(|byte| *byte == 0);
    let mut files = Vec::new();
    let mut indices = HashMap::new();
    while let Some(header) = entries.next() {
        if files.len() == MAX_FILES {
            return Err(CompareError::TooLarge.into());
        }
        let header = std::str::from_utf8(
            header
                .strip_prefix(b":")
                .context("invalid comparison change")?,
        )?;
        let (old_mode, new_mode, old_hash, new_hash, status) =
            parse_raw_change(header, oid_length)?;
        let path = entries
            .next()
            .filter(|path| !path.is_empty())
            .context("missing comparison path")?;
        let name = String::from_utf8_lossy(path);
        let action = match status {
            "A" => "added",
            "D" => "deleted",
            "M" | "T" => "modified",
            _ => anyhow::bail!("unexpected comparison change type"),
        };
        ensure!(
            indices.insert(path, files.len()).is_none(),
            "duplicate comparison path"
        );
        files.push(ComparedFile {
            from: if old_mode == "000000" {
                String::new()
            } else {
                name.to_string()
            },
            to: if new_mode == "000000" {
                String::new()
            } else {
                name.into_owned()
            },
            action,
            old_hash: if old_mode == "000000" {
                String::new()
            } else {
                old_hash.into()
            },
            new_hash: if new_mode == "000000" {
                String::new()
            } else {
                new_hash.into()
            },
            patch: String::new(),
        });
    }
    let mut start = 0;
    let mut file = None;
    let mut offset = 0;
    for line in patch.split_inclusive(|byte| *byte == b'\n') {
        if let Some(header) = line.strip_prefix(b"diff --git ") {
            if let Some(index) = file {
                append_patch(&mut files, index, &patch[start..offset]);
            }
            let filename = patch_path(header.strip_suffix(b"\n").unwrap_or(header))?;
            file = Some(
                *indices
                    .get(filename.as_slice())
                    .context("comparison patch has unknown path")?,
            );
            start = offset;
        }
        offset += line.len();
    }
    if let Some(index) = file {
        append_patch(&mut files, index, &patch[start..]);
    } else {
        ensure!(patch.is_empty(), "comparison patch has no paths");
    }
    Ok(files)
}

fn append_patch(files: &mut [ComparedFile], index: usize, patch: &[u8]) {
    // Git emits a placeholder for binary payloads without --binary. Keep its
    // metadata, and do not decode arbitrary file content as a path.
    files[index].patch.push_str(&String::from_utf8_lossy(patch));
}

fn parse_raw_change(header: &str, oid_length: usize) -> Result<(&str, &str, &str, &str, &str)> {
    let fields: Vec<_> = header.split_ascii_whitespace().collect();
    let &[old_mode, new_mode, old_hash, new_hash, status] = fields.as_slice() else {
        anyhow::bail!("invalid comparison change header");
    };
    ensure!(
        valid_oid(old_hash, oid_length) && valid_oid(new_hash, oid_length),
        "invalid comparison blob ID"
    );
    Ok((old_mode, new_mode, old_hash, new_hash, status))
}

fn patch_path(header: &[u8]) -> Result<Vec<u8>> {
    // With rename detection off, both sides carry the same pathname. Their
    // equal lengths locate the separator even when the path contains spaces.
    let middle = header.len() / 2;
    ensure!(
        header.len() % 2 == 1 && header.get(middle) == Some(&b' '),
        "invalid comparison patch header"
    );
    let (left, right) = (&header[..middle], &header[middle + 1..]);
    if let (Some(left), Some(right)) = (left.strip_prefix(b"a/"), right.strip_prefix(b"b/")) {
        ensure!(left == right, "comparison patch path mismatch");
        return Ok(left.to_vec());
    }
    let left = left
        .strip_prefix(b"\"a/")
        .and_then(|name| name.strip_suffix(b"\""));
    let right = right
        .strip_prefix(b"\"b/")
        .and_then(|name| name.strip_suffix(b"\""));
    let path = left
        .filter(|left| Some(*left) == right)
        .context("invalid quoted comparison path")?;
    unquote_path(path)
}

fn unquote_path(mut path: &[u8]) -> Result<Vec<u8>> {
    let mut bytes = Vec::with_capacity(path.len());
    while let Some((byte, rest)) = path.split_first() {
        path = rest;
        if *byte != b'\\' {
            bytes.push(*byte);
            continue;
        }
        let (&escape, rest) = path.split_first().context("incomplete Git path escape")?;
        path = rest;
        let byte = match escape {
            b'"' | b'\\' => escape,
            b'a' => 7,
            b'b' => 8,
            b't' => 9,
            b'n' => 10,
            b'v' => 11,
            b'f' => 12,
            b'r' => 13,
            b'0'..=b'3' => {
                let [second @ b'0'..=b'7', third @ b'0'..=b'7', remaining @ ..] = path else {
                    anyhow::bail!("invalid Git path octal escape");
                };
                path = remaining;
                (escape - b'0') * 64 + (second - b'0') * 8 + third - b'0'
            }
            _ => anyhow::bail!("unknown Git path escape"),
        };
        bytes.push(byte);
    }
    Ok(bytes)
}
