use std::{
    num::NonZeroUsize,
    path::PathBuf,
    process::Stdio,
    sync::{LazyLock, Mutex},
};

use anyhow::{Context, Result, ensure};
use tokio::{
    io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, BufReader},
    time::timeout,
};

use super::{Limits, MergeCandidateError, ReadRepository, Scratch};
use crate::{compare::parse_raw_change, file_tree::written_oid};

const MAX_ENTRY: u64 = 64 << 10;
const MAX_LISTING_METADATA: u64 = 128;
const MAX_CACHED_TREES: usize = 512;

#[derive(PartialEq, Eq, Hash)]
struct CachedTree(i64, PathBuf, String);

static TREES: LazyLock<Mutex<lru::LruCache<CachedTree, Usage>>> = LazyLock::new(|| {
    Mutex::new(lru::LruCache::new(
        NonZeroUsize::new(MAX_CACHED_TREES).unwrap(),
    ))
});

impl CachedTree {
    fn key(git: &ReadRepository, tree: &str) -> Self {
        Self(git.id, git.path.clone(), tree.into())
    }

    fn get(git: &ReadRepository, tree: &str) -> Option<Usage> {
        TREES.lock().ok()?.get(&Self::key(git, tree)).copied()
    }

    fn insert(git: &ReadRepository, tree: &str, usage: Usage) {
        if let Ok(mut entries) = TREES.lock() {
            entries.put(Self::key(git, tree), usage);
        }
    }
}

#[derive(Debug)]
pub(super) struct VerifiedTree {
    oid: String,
    usage: Usage,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Usage {
    files: u64,
    bytes: u64,
}

impl Usage {
    fn check(self, limits: Limits) -> Result<Self> {
        ensure!(
            self.files <= limits.tree_files && self.bytes <= limits.tree_bytes,
            MergeCandidateError::Limit
        );
        Ok(self)
    }

    async fn read(mut reader: impl AsyncBufRead + Unpin, limits: Limits) -> Result<Self> {
        let mut usage = Self::default();
        let mut entry = Vec::new();
        loop {
            entry.clear();
            if (&mut reader)
                .take(MAX_ENTRY)
                .read_until(0, &mut entry)
                .await?
                == 0
            {
                return Ok(usage);
            }
            ensure!(entry.last() == Some(&0), MergeCandidateError::Limit);
            let tab = entry
                .iter()
                .position(|&b| b == b'\t')
                .context("invalid tree entry")?;
            let mut fields = std::str::from_utf8(&entry[..tab])?.split_ascii_whitespace();
            let kind = fields.nth(1);
            let size = fields.nth(1).context("missing tree entry size")?;
            let bytes = match (kind, size) {
                (Some("commit"), "-") => 0,
                (Some("blob"), size) => size.parse::<u64>()?,
                _ => anyhow::bail!("invalid merge tree entry"),
            };
            usage.files += 1;
            usage.bytes = usage
                .bytes
                .checked_add(bytes)
                .ok_or(MergeCandidateError::Limit)?;
            usage.check(limits)?;
        }
    }
}

impl Scratch<'_> {
    async fn scan(&self, git: &ReadRepository, tip: &str) -> Result<Usage> {
        #[cfg(test)]
        tests::SCANS.set(tests::SCANS.get() + 1);
        let mut command = self.command(true);
        command.args(["ls-tree", "-rlz", "--full-tree", tip]);
        let mut child = self.spawn(git, command)?;
        timeout(self.limits.command_deadline, async {
            let stdout = child.take_stdout().context("missing merge tree output")?;
            let usage = Usage::read(BufReader::new(stdout), self.limits).await?;
            ensure!(
                child.wait().await?.success(),
                "could not inspect merge tree"
            );
            Ok(usage)
        })
        .await
        .context("merge tree inspection timed out")?
    }

    pub(super) async fn resolve_pair(
        &self,
        git: &ReadRepository,
        first: &str,
        second: &str,
        len: usize,
    ) -> Result<(String, String)> {
        let (status, output) = self
            .run(git, &["rev-parse", "--revs-only", first, second], None)
            .await?;
        ensure!(status.success(), "could not resolve merge objects");
        let (left, right) = std::str::from_utf8(&output)?
            .split_once('\n')
            .context("missing merge object")?;
        Ok((
            written_oid(left.as_bytes(), len)?,
            written_oid(right.as_bytes(), len)?,
        ))
    }

    pub(super) async fn verify_inputs(
        &self,
        git: &ReadRepository,
        before: &str,
        head: &str,
    ) -> Result<VerifiedTree> {
        let (before, head) = self
            .resolve_pair(
                git,
                &format!("{before}^{{tree}}"),
                &format!("{head}^{{tree}}"),
                head.len(),
            )
            .await?;
        if let Some(usage) = CachedTree::get(git, &head) {
            let verified = VerifiedTree {
                oid: head,
                usage: usage.check(self.limits)?,
            };
            self.verify_tree(git, &before, &verified).await?;
            return Ok(verified);
        }
        let base = match CachedTree::get(git, &before) {
            Some(usage) => usage.check(self.limits)?,
            None => {
                let usage = self.scan(git, &before).await?;
                CachedTree::insert(git, &before, usage);
                usage
            }
        };
        let verified = VerifiedTree {
            oid: before,
            usage: base,
        };
        let usage = self.verify_tree(git, &head, &verified).await?;
        Ok(VerifiedTree { oid: head, usage })
    }

    pub(super) async fn verify_tree(
        &self,
        git: &ReadRepository,
        tree: &str,
        base: &VerifiedTree,
    ) -> Result<Usage> {
        if tree == base.oid {
            return base.usage.check(self.limits);
        }
        if let Some(usage) = CachedTree::get(git, tree) {
            return usage.check(self.limits);
        }
        let usage = self.verify_delta(git, &base.oid, tree, base.usage).await?;
        CachedTree::insert(git, tree, usage);
        Ok(usage)
    }

    async fn verify_delta(
        &self,
        git: &ReadRepository,
        before: &str,
        head: &str,
        base: Usage,
    ) -> Result<Usage> {
        let diff = self
            .run(
                git,
                &[
                    "diff-tree",
                    "--no-commit-id",
                    "--raw",
                    "--no-abbrev",
                    "-r",
                    "-z",
                    "--no-renames",
                    "--ignore-submodules=none",
                    before,
                    head,
                    "--",
                ],
                None,
            )
            .await;
        let raw = match diff {
            Ok((status, raw)) => {
                ensure!(status.success(), "could not inspect merge tree changes");
                raw
            }
            Err(error) if matches!(error.downcast_ref(), Some(MergeCandidateError::Limit)) => {
                return self.scan(git, head).await;
            }
            Err(error) => return Err(error),
        };
        if raw.is_empty() {
            return Ok(base);
        }
        let mut files = i128::from(base.files);
        let mut bytes = i128::from(base.bytes);
        let mut ids = String::new();
        let mut signs = Vec::new();
        let raw = raw.strip_suffix(b"\0").context("incomplete tree diff")?;
        let mut entries = raw.split(|&b| b == 0);
        while let Some(header) = entries.next() {
            let header = header.strip_prefix(b":").context("invalid tree diff")?;
            let (old, new, from, to, status) =
                parse_raw_change(std::str::from_utf8(header)?, head.len())?;
            ensure!(
                matches!(status, "A" | "D" | "M" | "T"),
                "invalid tree diff status"
            );
            let path = entries
                .next()
                .filter(|path| !path.is_empty())
                .context("missing tree diff path")?;
            if path.len() as u64 + MAX_LISTING_METADATA > MAX_ENTRY {
                return self.scan(git, head).await;
            }
            for (mode, oid, sign) in [(old, from, -1), (new, to, 1)] {
                if mode == "000000" {
                    continue;
                }
                files += sign;
                if mode != "160000" {
                    ids.push_str(oid);
                    ids.push('\n');
                    signs.push(sign);
                }
            }
        }
        let sizes = ReadRepository::object_sizes_with(&ids, |args| {
            let mut command = self.command(true);
            command.args(args).stdin(Stdio::piped());
            self.spawn(git, command)
        })
        .await?;
        for (size, sign) in sizes.into_iter().zip(signs) {
            bytes += i128::from(size) * sign;
        }
        Usage {
            files: files.try_into().map_err(|_| MergeCandidateError::Limit)?,
            bytes: bytes.try_into().map_err(|_| MergeCandidateError::Limit)?,
        }
        .check(self.limits)
    }
}

#[cfg(test)]
mod tests {
    use std::{io::Write, time::Duration};

    use super::*;
    use crate::{
        RepositoryLayout,
        file_tree::{write_file_commit, write_object},
        lock_repository_for_read,
        merge_candidate::new_scratch,
        provision_repository,
    };

    thread_local! {
        pub(super) static SCANS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    }

    #[tokio::test]
    async fn streamed_tree_handles_split_records_gitlinks_limits_and_truncation() -> Result<()> {
        let limits = Limits {
            tree_files: 2,
            tree_bytes: 5,
            ..Limits::default()
        };
        let raw = b"100644 blob abc 5\t\xff\n\t\0".as_slice();
        let link = b"160000 commit def -\tmodule\0".as_slice();
        let data = [raw, link].concat();
        let reader = BufReader::with_capacity(3, data.as_slice());
        assert_eq!(
            Usage::read(reader, limits).await?,
            Usage { files: 2, bytes: 5 }
        );
        for invalid in [
            [raw, raw].concat(),
            [raw, link, link].concat(),
            raw[..raw.len() - 1].to_vec(),
            vec![b'x'; MAX_ENTRY as usize],
        ] {
            let error = Usage::read(invalid.as_slice(), limits).await.unwrap_err();
            assert!(matches!(
                error.downcast_ref(),
                Some(MergeCandidateError::Limit)
            ));
        }
        Ok(())
    }

    #[tokio::test]
    async fn branch_delta_matches_full_scan_over_large_tree_and_enforces_final_totals() -> Result<()>
    {
        let root = tempfile::tempdir()?;
        provision_repository(
            root.path().to_owned(),
            "team".into(),
            "assets".into(),
            1,
            RepositoryLayout::Id,
        )
        .await
        .expect("provision repository")
        .complete(true)
        .await?;
        let lock = lock_repository_for_read(root.path(), 1, Duration::from_secs(5)).await?;
        let git = lock
            .open("team", "assets")
            .await?
            .context("missing repository")?;
        let (mut scratch, _quarantine) = new_scratch(&git, 40, "author", "a@example.test").await?;
        let small = write_object(&git, &scratch, &"0".repeat(40), "blob", b"a").await?;
        let large = write_object(&git, &scratch, &small, "blob", b"12345").await?;
        let tree = async |entries: &[u8]| -> Result<String> {
            let (status, output) = scratch
                .run(&git, &["mktree", "--missing", "-z"], Some(entries))
                .await?;
            ensure!(status.success(), "could not construct test tree");
            written_oid(&output, 40)
        };
        let empty = tree(&[]).await?;
        let mut entries = Vec::new();
        let name = "a".repeat(200);
        for i in 0..50_001 {
            write!(entries, "100644 blob {small}\t{name}{i:05}\0")?;
        }
        let unchanged = entries.len();
        write!(
            entries,
            "100644 blob {large}\tdeleted\x00100644 blob {small}\tmodified\0"
        )?;
        let base_tree = tree(&entries).await?;
        let (status, commit) = scratch
            .run(&git, &["commit-tree", &base_tree, "-m", "base"], None)
            .await?;
        ensure!(status.success(), "could not create base commit");
        let before = written_oid(&commit, 40)?;
        entries.truncate(unchanged);
        write!(
            entries,
            "100644 blob {large}\tadded\x00100755 blob {large}\tmodified\x00160000 commit {}\tsubmodule\0",
            "f".repeat(40)
        )?;
        let head_tree = tree(&entries).await?;
        write!(entries, "100644 blob {large}\tmerged\0")?;
        let merged_tree = tree(&entries).await?;
        let head = write_file_commit(&git, &scratch, &before, &head_tree, "feature").await?;
        let equivalent = write_file_commit(&git, &scratch, &head, &head_tree, "same tree").await?;
        let long_path = "p".repeat(MAX_ENTRY as usize);
        let oversized = tree(format!("100644 blob {small}\t{long_path}\0").as_bytes()).await?;
        assert!(scratch.scan(&git, &before).await.is_err());
        scratch.limits.tree_files = 50_004;
        scratch.limits.tree_bytes = 50_011;
        SCANS.set(0);
        let verified = scratch.verify_inputs(&git, &before, &head).await?;
        let usage = verified.usage;
        assert_eq!(verified.oid, head_tree);
        assert_eq!(SCANS.get(), 1);
        let repeated = scratch.verify_inputs(&git, &before, &equivalent).await?;
        assert_eq!(repeated.usage, usage);
        assert_eq!(
            scratch.verify_tree(&git, &head_tree, &verified).await?,
            usage
        );
        let err = scratch
            .verify_tree(&git, &merged_tree, &verified)
            .await
            .unwrap_err();
        assert!(matches!(
            err.downcast_ref(),
            Some(MergeCandidateError::Limit)
        ));
        assert!(CachedTree::get(&git, &merged_tree).is_none());
        assert!(
            scratch
                .verify_inputs(&git, &"f".repeat(40), &head)
                .await
                .is_err()
        );
        assert_eq!(SCANS.get(), 1);
        assert_eq!(
            usage,
            Usage {
                files: 50_004,
                bytes: 50_011
            }
        );
        assert_eq!(scratch.scan(&git, &head).await?, usage);
        assert_eq!(
            scratch
                .verify_delta(&git, &empty, &head, Usage::default())
                .await?,
            usage
        );
        let base = scratch.scan(&git, &before).await?;
        assert_eq!(
            scratch.verify_delta(&git, &head, &base_tree, usage).await?,
            base
        );
        scratch.limits.tree_bytes -= 1;
        let err = scratch
            .verify_inputs(&git, &head, &before)
            .await
            .unwrap_err();
        assert!(matches!(
            err.downcast_ref(),
            Some(MergeCandidateError::Limit)
        ));
        let err = scratch
            .verify_delta(&git, &before, &head, base)
            .await
            .unwrap_err();
        assert!(matches!(
            err.downcast_ref(),
            Some(MergeCandidateError::Limit)
        ));
        scratch.limits.tree_bytes += 1;
        scratch.limits.tree_files -= 1;
        let err = scratch
            .verify_inputs(&git, &before, &head)
            .await
            .unwrap_err();
        assert!(matches!(
            err.downcast_ref(),
            Some(MergeCandidateError::Limit)
        ));
        let err = scratch
            .verify_delta(&git, &before, &head, base)
            .await
            .unwrap_err();
        assert!(matches!(
            err.downcast_ref(),
            Some(MergeCandidateError::Limit)
        ));
        let error = scratch
            .verify_inputs(&git, &empty, &oversized)
            .await
            .unwrap_err();
        assert!(matches!(
            error.downcast_ref(),
            Some(MergeCandidateError::Limit)
        ));
        assert!(CachedTree::get(&git, &oversized).is_none());
        Ok(())
    }
}
