use crate::{
    client::{Client, Job},
    workflow::Step,
};
use anyhow::{Context, Result, ensure};
use futures_util::{StreamExt, TryStreamExt, stream};
use globset::{Glob, GlobSet, GlobSetBuilder};
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use tokio::{io::AsyncWriteExt, sync::mpsc};

#[derive(Deserialize)]
#[serde(untagged)]
pub(crate) enum Selection {
    Enabled(bool),
    Paths(Vec<String>),
}

impl Default for Selection {
    fn default() -> Self {
        Self::Enabled(false)
    }
}

impl Selection {
    pub fn patterns(&self, steps: &[Step]) -> Result<Option<GlobSet>> {
        let mut builder = GlobSetBuilder::new();
        match self {
            Self::Enabled(enabled) => {
                if !enabled
                    && !steps.iter().any(|step| {
                        step.uses.starts_with("actions/checkout@")
                            && step
                                .with
                                .get("lfs")
                                .is_some_and(|s| s.eq_ignore_ascii_case("true"))
                    })
                {
                    return Ok(None);
                }
                builder.add(Glob::new("**")?);
            }
            Self::Paths(paths) => {
                ensure!(
                    (1..=128).contains(&paths.len()),
                    "expected 1–128 LFS path patterns"
                );
                for pattern in paths {
                    ensure!(
                        !pattern.is_empty() && pattern.len() <= 1024,
                        "invalid LFS path pattern"
                    );
                    builder.add(Glob::new(pattern)?);
                }
            }
        }
        Ok(Some(builder.build()?))
    }
}

pub fn pointer(data: &[u8]) -> Option<(&str, u64)> {
    let mut lines = std::str::from_utf8(data).ok()?.lines();
    if lines.next()? != "version https://git-lfs.github.com/spec/v1" {
        return None;
    }
    let oid = lines.next()?.strip_prefix("oid sha256:")?;
    let size = lines.next()?.strip_prefix("size ")?.parse().ok()?;
    (lines.next().is_none()
        && oid.len() == 64
        && oid.bytes().all(|b| b.is_ascii_hexdigit())
        && size <= 5u64 << 30)
        .then_some((oid, size))
}

struct Asset {
    path: String,
    oid: String,
    size: u64,
    permissions: fs::Permissions,
}

fn collect(root: PathBuf, patterns: GlobSet, send: mpsc::Sender<Asset>) -> Result<()> {
    let mut dirs = vec![root.clone()];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(dir)? {
            if send.is_closed() {
                return Ok(());
            }
            let entry = entry?;
            let kind = entry.file_type()?;
            let path = entry.path();
            if kind.is_dir() && entry.file_name() != ".git" {
                dirs.push(path);
                continue;
            }
            let relative = path.strip_prefix(&root)?;
            if !kind.is_file() || !patterns.is_match(relative) {
                continue;
            }
            let meta = entry.metadata()?;
            if !(120..=1024).contains(&meta.len()) {
                continue;
            }
            let bytes = fs::read(&path)?;
            if let Some((oid, size)) = pointer(&bytes) {
                let asset = Asset {
                    path: relative
                        .to_str()
                        .context("LFS path must be UTF-8")?
                        .to_owned(),
                    oid: oid.to_owned(),
                    size,
                    permissions: meta.permissions(),
                };
                if send.blocking_send(asset).is_err() {
                    return Ok(());
                }
            }
        }
    }
    Ok(())
}

pub async fn hydrate(
    root: &Path,
    job: &Job,
    client: &Client,
    patterns: Option<&GlobSet>,
) -> Result<()> {
    let Some(patterns) = patterns.cloned() else {
        return Ok(());
    };
    let (send, queue) = mpsc::channel(16);
    let base = root.to_path_buf();
    let scan = tokio::task::spawn_blocking(move || collect(base, patterns, send));
    stream::unfold(queue, |mut queue| async move {
        queue.recv().await.map(|asset| (asset, queue))
    })
    .map(Ok::<_, anyhow::Error>)
    .try_for_each_concurrent(4, |asset| async move {
        let mut response = client.lfs(job, &asset.path).await?;
        let target = root.join(&asset.path);
        let temporary =
            tempfile::NamedTempFile::new_in(root.parent().context("missing workspace parent")?)?;
        let (file, path) = temporary.into_parts();
        let mut file = tokio::fs::File::from_std(file);
        let mut digest = Sha256::new();
        let mut remaining = asset.size;
        while let Some(chunk) = tokio::time::timeout(Duration::from_secs(60), response.chunk())
            .await?
            .map_err(reqwest::Error::without_url)?
        {
            remaining = remaining
                .checked_sub(chunk.len() as u64)
                .context("LFS object exceeds declared size")?;
            digest.update(&chunk);
            file.write_all(&chunk).await?;
        }
        ensure!(
            remaining == 0 && hex::encode(digest.finalize()) == asset.oid,
            "LFS integrity check failed for {}",
            asset.path
        );
        file.flush().await?;
        file.set_permissions(asset.permissions).await?;
        drop(file);
        path.persist(target)?;
        Ok(())
    })
    .await?;
    scan.await?
}
