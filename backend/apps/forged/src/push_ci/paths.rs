use anyhow::{Context, Result, ensure};
use forged_git::ReadRepository;
use tokio::io::AsyncReadExt;

use super::{object_id, source::read_bounded};

const MAX_PATH_OUTPUT: u64 = 8 * 1024 * 1024;
const MAX_MERGE_BASE_OUTPUT: u64 = 65;

pub(super) async fn pull_request_paths(
    repo: &ReadRepository,
    target: &str,
    head: &str,
) -> Result<Option<Vec<u8>>> {
    ensure!(
        object_id(target) && object_id(head),
        "invalid PR comparison commits"
    );
    let mut process = repo.spawn_read(&["merge-base", target, head]).await?;
    let mut merge_base = Vec::new();
    process
        .take_stdout()
        .context("Git merge-base output unavailable")?
        .take(MAX_MERGE_BASE_OUTPUT + 1)
        .read_to_end(&mut merge_base)
        .await?;
    if merge_base.len() as u64 > MAX_MERGE_BASE_OUTPUT {
        return Ok(None);
    }
    let status = process.wait().await?;
    if status.code() == Some(1) && merge_base.is_empty() {
        return tree_paths(repo, head).await;
    }
    ensure!(status.success(), "could not find pull request merge base");
    let base = std::str::from_utf8(&merge_base)?
        .strip_suffix('\n')
        .context("Git merge-base output is incomplete")?;
    if !object_id(base) || base.len() != head.len() {
        return Ok(None);
    }
    diff_paths(repo, base, head).await
}

pub(super) async fn push_paths(
    repo: &ReadRepository,
    before: &str,
    head: &str,
) -> Result<Option<Vec<u8>>> {
    ensure!(
        object_id(before) && object_id(head) && before.len() == head.len(),
        "invalid push comparison commits"
    );
    if before.bytes().all(|byte| byte == b'0') {
        return tree_paths(repo, head).await;
    }
    diff_paths(repo, before, head).await
}

async fn tree_paths(repo: &ReadRepository, head: &str) -> Result<Option<Vec<u8>>> {
    read_bounded(
        repo,
        &["ls-tree", "-rz", "--name-only", head],
        MAX_PATH_OUTPUT,
        "list workflow paths",
    )
    .await
}

async fn diff_paths(repo: &ReadRepository, base: &str, head: &str) -> Result<Option<Vec<u8>>> {
    read_bounded(
        repo,
        &[
            "diff-tree",
            "--no-commit-id",
            "-r",
            "-z",
            "--name-only",
            "--no-renames",
            "--ignore-submodules=none",
            base,
            head,
            "--",
        ],
        MAX_PATH_OUTPUT,
        "compare workflow paths",
    )
    .await
}
