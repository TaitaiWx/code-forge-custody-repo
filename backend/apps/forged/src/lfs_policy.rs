use anyhow::{Result, bail};
use forged_git::{ReadRepository, ReceiveUpdate, git_push_command};
use forged_store::Store;
use std::{
    path::Path,
    process::{ExitStatus, Stdio},
};

pub(crate) const CONFLICT: &str = "a changed file is locked by another user in Git LFS";

pub(crate) async fn conflict<F: Future<Output = Result<bool>> + Send>(
    store: &Store,
    repo: i64,
    actor: i64,
    changed: impl Fn(Vec<String>) -> F + Send,
) -> Result<bool> {
    let mut cursor = 0;
    loop {
        let locks = store.lfs_locks(repo, cursor, 48, None, None).await?;
        if let Some(last) = locks.last() {
            cursor = last.id
        }
        let paths: Vec<_> = locks
            .iter()
            .filter(|l| l.owner_id != actor)
            .map(|l| l.path.clone())
            .collect();
        if !paths.is_empty() && changed(paths).await? {
            return Ok(true);
        }
        if locks.len() < 48 {
            return Ok(false);
        }
    }
}

fn diff<'a>(before: &'a str, after: &'a str, paths: &'a [String]) -> Vec<&'a str> {
    let mut args = vec![
        "--literal-pathspecs",
        "diff-tree",
        "--quiet",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        "-r",
        before,
        after,
        "--",
    ];
    args.extend(paths.iter().map(String::as_str));
    args
}

fn changed(status: ExitStatus) -> Result<bool> {
    match status.code() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => bail!("could not verify LFS locks"),
    }
}

pub(crate) async fn merge(
    store: &Store,
    repo: &ReadRepository,
    actor: i64,
    base: &str,
    result: &str,
) -> Result<bool> {
    conflict(store, repo.repository_id(), actor, |paths| async move {
        let (status, _) = repo.read_output(&diff(base, result, &paths)).await?;
        changed(status)
    })
    .await
}

pub(crate) async fn push(
    repo: &Path,
    quarantine: Option<&Path>,
    updates: &[ReceiveUpdate],
    paths: &[String],
) -> Result<bool> {
    for update in updates {
        if !update.name.starts_with("refs/heads/") || update.after.bytes().all(|b| b == b'0') {
            continue;
        }
        let before = if update.before.bytes().all(|b| b == b'0') {
            let status = tokio::process::Command::from(git_push_command(repo, quarantine)?)
                .args(["rev-parse", "--verify", "--quiet", "HEAD"])
                .stdout(Stdio::null())
                .kill_on_drop(true)
                .status()
                .await?;
            if status.success() {
                "HEAD"
            } else {
                forged_git::empty_tree(update.after.len())?
            }
        } else {
            &update.before
        };
        let status = tokio::process::Command::from(git_push_command(repo, quarantine)?)
            .args(diff(before, &update.after, paths))
            .stdout(Stdio::null())
            .kill_on_drop(true)
            .status()
            .await?;
        if changed(status)? {
            return Ok(true);
        }
    }
    Ok(false)
}
