use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use tokio::time::timeout;

use crate::ReadRepository;

fn needs_bitmap(directory: &Path) -> Result<bool> {
    let mut newest_pack = None;
    let mut bitmap = None;
    for entry in std::fs::read_dir(directory)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let newest = if name.starts_with("pack-") && name.ends_with(".pack") {
            &mut newest_pack
        } else if name.starts_with("multi-pack-index-") && name.ends_with(".bitmap") {
            &mut bitmap
        } else {
            continue;
        };
        let metadata = entry.metadata()?;
        ensure!(metadata.is_file(), "unexpected pack directory entry");
        *newest = (*newest).max(Some(metadata.modified()?));
    }
    Ok(newest_pack.is_some()
        && (newest_pack > bitmap || !directory.join("multi-pack-index").try_exists()?))
}

impl ReadRepository {
    pub async fn maintain_indexes(&self) -> Result<()> {
        self.require_live_objects()?;
        if crate::GIT_VERSION.get().is_some_and(|&v| v < (2, 34)) {
            return Ok(());
        }
        let packing = crate::limits::packing()?;
        let Ok(_permit) = packing.packs.slots.try_acquire() else {
            return Ok(());
        };
        timeout(Duration::from_secs(300), async {
            self.index_command(&[
                "-c",
                "maintenance.autoDetach=false",
                "-c",
                "gc.autoDetach=false",
                "maintenance",
                "run",
                "--auto",
                "--task=loose-objects",
                "--task=incremental-repack",
            ])
            .await?;
            self.index_command(&[
                "commit-graph",
                "write",
                "--reachable",
                "--split",
                "--changed-paths",
            ])
            .await?;
            let directory = self.path.join("objects/pack");
            if tokio::task::spawn_blocking(move || needs_bitmap(&directory)).await?? {
                self.index_command(&["multi-pack-index", "write", "--bitmap"])
                    .await?;
            }
            Ok(())
        })
        .await
        .context("Git index maintenance timed out")?
    }

    async fn index_command(&self, args: &[&str]) -> Result<()> {
        let mut command = crate::read_process::command_for_path(&self.path);
        command
            .args(["-c", "pack.threads=1", "-c", "core.hooksPath=/dev/null"])
            .args(args)
            .stdout(std::process::Stdio::null());
        let status = self.spawn(command)?.wait().await?;
        ensure!(
            status.success(),
            "Git index maintenance {args:?} failed with {status}"
        );
        Ok(())
    }
}

#[tokio::test]
async fn native_indexes_preserve_reachable_objects() -> Result<()> {
    use crate::{RepositoryLayout, lock_repository_for_read, provision_repository};
    let root = tempfile::tempdir()?;
    provision_repository(
        root.path().to_owned(),
        "org".into(),
        "repo".into(),
        1,
        RepositoryLayout::Id,
    )
    .await
    .expect("provision repository")
    .complete(true)
    .await?;
    let lock = lock_repository_for_read(root.path(), 1, Duration::from_secs(5)).await?;
    let git = lock
        .open("org", "repo")
        .await?
        .context("missing repository")?;
    git.maintain_indexes().await?;
    let write = async |args: &[&str]| -> Result<String> {
        let (status, bytes) = git.read_output(args).await?;
        ensure!(status.success(), "Git command {args:?} failed");
        Ok(String::from_utf8(bytes)?.trim().to_owned())
    };
    let tree = write(&["mktree"]).await?;
    let commit = write(&[
        "-c",
        "user.name=Author",
        "-c",
        "user.email=user@example.test",
        "commit-tree",
        &tree,
        "-m",
        "Initial",
    ])
    .await?;
    write(&["update-ref", "refs/heads/main", &commit]).await?;
    write(&["repack", "-a"]).await?;
    let directory = git.path.join("objects/pack");
    assert!(needs_bitmap(&directory)?);
    git.maintain_indexes().await?;
    assert!(!needs_bitmap(&directory)?);
    git.maintain_indexes().await?;
    assert!(
        git.path
            .join("objects/info/commit-graphs/commit-graph-chain")
            .is_file()
    );
    for command in [
        &["commit-graph", "verify"][..],
        &["multi-pack-index", "verify"],
        &["fsck", "--strict"],
    ] {
        assert!(git.read_output(command).await?.0.success());
    }
    assert_eq!(
        git.resolve_commit("refs/heads/main").await?.as_deref(),
        Some(commit.as_str())
    );
    Ok(())
}
