use std::ops::Range;

use anyhow::{Context, Result, ensure};

use crate::{
    MergeCandidateError, ReadRepository,
    journal::{valid_object_id, zero_oid},
    merge_candidate::{Scratch, bounded_read, run_bounded},
};

pub(crate) const MAX_TREE_BYTES: usize = 8 << 20;
pub(crate) const MAX_MESSAGE_BYTES: usize = 256 << 10;
const MAX_SOURCE_COMMIT_BYTES: u64 = 1 << 20;
const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_DEPTH: usize = 64;

pub(crate) fn valid_file_path(path: &str) -> bool {
    !path.contains('\0')
        && !path
            .split('/')
            .any(|part| matches!(part, "" | "." | "..") || part.eq_ignore_ascii_case(".git"))
}

pub(crate) fn file_path_within_limits(path: &str) -> bool {
    path.len() <= MAX_PATH_BYTES && path.split('/').count() <= MAX_PATH_DEPTH
}

pub(crate) struct TreeEntry<'a> {
    pub mode: &'a [u8],
    pub name: &'a [u8],
    pub extent: Range<usize>,
    pub oid: Range<usize>,
}

// Git stores the mode, space, literal name, NUL and raw OID in each tree entry.
pub(crate) fn tree_entry_at(tree: &[u8], offset: usize, oid_size: usize) -> Result<TreeEntry<'_>> {
    let tail = &tree[offset..];
    let terminator = tail
        .iter()
        .position(|&byte| byte == 0)
        .context("invalid tree entry name")?;
    let header = &tail[..terminator];
    let mode_end = header
        .iter()
        .position(|&byte| byte == b' ')
        .context("invalid tree entry mode")?;
    let oid_start = offset + terminator + 1;
    let oid_end = oid_start + oid_size;
    ensure!(oid_end <= tree.len(), "invalid tree entry object ID");
    Ok(TreeEntry {
        mode: &header[..mode_end],
        name: &header[mode_end + 1..],
        extent: offset..oid_end,
        oid: oid_start..oid_end,
    })
}

pub(crate) async fn exact_commit(git: &ReadRepository, oid: &str) -> Result<bool> {
    let size = object_size(git, "commit", oid).await?;
    if size.is_some_and(|size| size > MAX_SOURCE_COMMIT_BYTES) {
        return Err(MergeCandidateError::Limit.into());
    }
    Ok(size.is_some())
}

async fn object_size(git: &ReadRepository, kind: &str, oid: &str) -> Result<Option<u64>> {
    let child = git.spawn_read_with_input(&[
        "cat-file",
        "--batch-check=%(objectname) %(objecttype) %(objectsize)",
    ])?;
    let input = format!("{oid}\n");
    let (status, output) = run_bounded(child, 128, Some(input.as_bytes())).await?;
    ensure!(status.success(), "could not inspect Git object");
    let mut fields = std::str::from_utf8(&output)?.split_ascii_whitespace();
    let (Some(resolved), Some(actual_kind)) = (fields.next(), fields.next()) else {
        anyhow::bail!("invalid Git object descriptor");
    };
    if actual_kind != kind || (valid_object_id(oid) && !resolved.eq_ignore_ascii_case(oid)) {
        return Ok(None);
    }
    let size = fields.next().context("missing Git object size")?;
    Ok(Some(size.parse()?))
}

pub(crate) async fn read_object(
    git: &ReadRepository,
    kind: &str,
    oid: &str,
    limit: usize,
) -> Result<Option<Vec<u8>>> {
    let Some(size) = object_size(git, kind, oid).await? else {
        return Ok(None);
    };
    if size > limit as u64 {
        return Err(MergeCandidateError::Limit.into());
    }
    let (status, bytes) = bounded_read(git, &["cat-file", kind, oid], size).await?;
    ensure!(
        status.success() && bytes.len() as u64 == size,
        "incomplete Git object"
    );
    Ok(Some(bytes))
}

pub(crate) async fn write_object(
    git: &ReadRepository,
    scratch: &Scratch<'_>,
    before: &str,
    kind: &str,
    bytes: &[u8],
) -> Result<String> {
    let (status, output) = scratch
        .run(
            git,
            &["hash-object", "-w", "-t", kind, "--stdin"],
            Some(bytes),
        )
        .await?;
    ensure!(status.success(), "could not write Git object");
    written_oid(&output, before.len())
}

pub(crate) async fn write_file_commit(
    git: &ReadRepository,
    scratch: &Scratch<'_>,
    before: &str,
    tree: &str,
    message: &str,
) -> Result<String> {
    let (status, output) = scratch
        .run(
            git,
            &["commit-tree", tree, "-p", before, "--no-gpg-sign"],
            Some(message.as_bytes()),
        )
        .await?;
    ensure!(status.success(), "could not commit file change");
    written_oid(&output, before.len())
}

pub(crate) fn written_oid(output: &[u8], len: usize) -> Result<String> {
    let oid = std::str::from_utf8(output)?.trim_end();
    ensure!(
        oid.len() == len && valid_object_id(oid) && !zero_oid(oid),
        "invalid Git object ID"
    );
    Ok(oid.to_owned())
}
