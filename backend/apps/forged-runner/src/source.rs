use std::{collections::VecDeque, env, path::Path, process::Stdio, sync::Arc};

use anyhow::{Context, Result, ensure};
use futures_util::TryStreamExt;
use reqwest::{Response, StatusCode};
use sha2::{Digest, Sha256};
use tempfile::TempDir;
use tokio::{
    fs,
    io::{AsyncRead, AsyncWriteExt},
    process::Command,
    sync::{Mutex, OwnedSemaphorePermit, Semaphore},
    time::{Duration, timeout},
};
use tokio_util::io::StreamReader;

use crate::client::{Client, Job, SOURCE_BASE};

const MAX_REPOSITORIES: usize = 8;
const MAX_BYTES: u64 = 512 << 20;
const MAX_PACKS: usize = 32;

#[derive(PartialEq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Transfer {
    Full,
    Delta,
    Cached,
    Retry,
}

#[derive(Default)]
pub struct SourceCache {
    slots: Mutex<VecDeque<Slot>>,
    transfers: forged_concurrency::Batches<(i64, String), Mutex<Option<Arc<Snapshot>>>>,
}

type Slot = (i64, Arc<Mutex<Arc<Snapshot>>>);

struct Checkout {
    slot: Arc<Mutex<Arc<Snapshot>>>,
    original: Arc<Snapshot>,
    snapshot: Snapshot,
}

impl Checkout {
    async fn publish(self) -> Arc<Snapshot> {
        let snapshot = Arc::new(self.snapshot);
        let mut current = self.slot.lock().await;
        if Arc::ptr_eq(&current, &self.original) {
            *current = snapshot.clone();
        }
        snapshot
    }

    async fn load(
        mut self,
        cache: &SourceCache,
        dir: &Path,
        job: &Job,
        client: &Client,
    ) -> Result<Transfer> {
        if !self.snapshot.bases().contains(&job.commit_sha.as_str()) {
            let pending = cache.transfers.join((job.repo_id, job.commit_sha.clone()));
            if let Ok(mut result) = timeout(Duration::from_secs(5), pending.lock()).await {
                if let Some(shared) = result.as_deref() {
                    if !shared.packs.is_empty() {
                        self.snapshot = shared.clone();
                    }
                } else {
                    let mode = fetch(dir, job, client, Some(&mut self.snapshot)).await?;
                    *result = Some(self.publish().await);
                    return Ok(mode);
                }
            }
        }
        let mode = fetch(dir, job, client, Some(&mut self.snapshot)).await?;
        if mode != Transfer::Cached {
            self.publish().await;
        }
        Ok(mode)
    }
}

#[derive(Clone)]
struct Snapshot {
    parent: Option<String>,
    packs: Vec<Arc<Pack>>,
    bytes: Arc<Semaphore>,
}

impl Default for Snapshot {
    fn default() -> Self {
        Self {
            parent: None,
            packs: Vec::new(),
            bytes: Arc::new(Semaphore::new(MAX_BYTES as usize)),
        }
    }
}

struct Pack {
    commit: String,
    _bytes: OwnedSemaphorePermit,
    directory: TempDir,
    files: [(String, [u8; 32]); 2],
}

impl SourceCache {
    async fn acquire(&self, repo: i64) -> Option<Checkout> {
        let mut entries = self.slots.lock().await;
        let mut evicted = None;
        let slot = if let Some(index) = entries.iter().position(|(id, _)| *id == repo) {
            entries.remove(index)?.1
        } else {
            if entries.len() == MAX_REPOSITORIES {
                let idle = entries
                    .iter()
                    .position(|(_, entry)| Arc::strong_count(entry) == 1)?;
                evicted = entries.remove(idle);
            }
            Arc::new(Mutex::new(Arc::default()))
        };
        entries.push_back((repo, Arc::clone(&slot)));
        drop(entries);
        drop(evicted);
        let original = slot.lock().await.clone();
        let snapshot = (*original).clone();
        Some(Checkout {
            slot,
            original,
            snapshot,
        })
    }
}

impl Snapshot {
    fn clear(&mut self) {
        self.parent = None;
        self.packs.clear();
    }

    fn bases(&self) -> Vec<&str> {
        self.packs
            .iter()
            .rev()
            .map(|pack| pack.commit.as_str())
            .chain(self.parent.as_deref())
            .take(2)
            .collect()
    }

    async fn restore_base(&mut self, workspace: &Path, base: &str) -> Result<()> {
        let dir = workspace.join(".git/objects/pack");
        if self.packs.len() > 1 && self.packs.last().is_some_and(|tip| tip.commit != base) {
            self.packs.pop();
        }
        self.restore(&dir).await?;
        if self.packs.last().is_some_and(|tip| tip.commit == base) {
            return Ok(());
        }
        ensure!(self.parent.as_deref() == Some(base), "unknown source base");
        let staging = tempfile::tempdir_in(workspace.join(".git/objects"))?;
        let prefix = staging.path().join("pack");
        let hash = git(
            workspace,
            &[
                "-c",
                "pack.threads=1",
                "pack-objects",
                "--revs",
                prefix.to_str().context("invalid pack path")?,
            ],
            Some(&mut format!("{base}\n").as_bytes()),
        )
        .await?;
        fs::set_permissions(staging.path(), fs::metadata(&dir).await?.permissions()).await?;
        fs::remove_dir_all(&dir).await?;
        fs::rename(staging.path(), &dir).await?;
        verify_source(workspace, base).await?;
        self.clear();
        self.append(workspace, base, &format!("pack\t{hash}"))
            .await?;
        ensure!(!self.packs.is_empty(), "parent pack exceeds cache limit");
        Ok(())
    }

    async fn restore(&self, dir: &Path) -> Result<()> {
        let packs = self.packs.clone();
        let dir = dir.to_owned();
        tokio::task::spawn_blocking(move || {
            let mut buffer = Vec::new();
            for pack in packs {
                for (file, digest) in &pack.files {
                    let actual = copy_file(pack.directory.path(), &dir, file, &mut buffer)?;
                    ensure!(actual == *digest, "source cache checksum mismatch");
                }
            }
            Ok(())
        })
        .await?
    }

    async fn append(&mut self, workspace: &Path, commit: &str, output: &str) -> Result<()> {
        let hash = output
            .strip_prefix("pack\t")
            .context("unexpected pack identity")?;
        ensure!(
            hash.len() == commit.len() && valid_revision(hash),
            "invalid pack identity"
        );
        let files = [format!("pack-{hash}.pack"), format!("pack-{hash}.idx")];
        let dir = workspace.join(".git/objects/pack");
        if self.packs.len() == MAX_PACKS {
            self.clear();
            return Ok(());
        }
        let root = workspace
            .parent()
            .and_then(Path::parent)
            .context("missing runner state")?
            .to_owned();
        let bytes = self.bytes.clone();
        let revision = commit.to_owned();
        let pack = tokio::task::spawn_blocking(move || -> Result<Option<Pack>> {
            let [pack, index] = files;
            let size = |name: &str| std::fs::metadata(dir.join(name)).map(|m| m.len());
            let total = size(&pack)?.saturating_add(size(&index)?);
            if total > MAX_BYTES {
                return Ok(None);
            }
            let Ok(reservation) = bytes.try_acquire_many_owned(total as u32) else {
                return Ok(None);
            };
            let directory = tempfile::tempdir_in(root)?;
            let mut buffer = Vec::new();
            let data = copy_file(&dir, directory.path(), &pack, &mut buffer)?;
            let offsets = copy_file(&dir, directory.path(), &index, &mut buffer)?;
            Ok(Some(Pack {
                commit: revision,
                _bytes: reservation,
                directory,
                files: [(pack, data), (index, offsets)],
            }))
        })
        .await??;
        let Some(pack) = pack else {
            self.clear();
            return Ok(());
        };
        if self.packs.is_empty() {
            self.parent = git(
                workspace,
                &["rev-parse", "--verify", "--quiet", &format!("{commit}^1")],
                None,
            )
            .await
            .ok()
            .filter(|sha| valid_revision(sha));
        }
        self.packs.push(Arc::new(pack));
        Ok(())
    }
}

fn copy_file(from: &Path, to: &Path, name: &str, buffer: &mut Vec<u8>) -> Result<[u8; 32]> {
    use std::{
        fs::File,
        io::{Read, Write},
        os::unix::fs::OpenOptionsExt,
    };
    let source = from.join(name);
    let target = to.join(name);
    let mut input = File::options()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(source)?;
    let metadata = input.metadata()?;
    ensure!(
        metadata.is_file() && metadata.len() <= MAX_BYTES,
        "invalid source cache file"
    );
    let mut output = File::create_new(target)?;
    let mut digest = Sha256::new();
    let mut remaining = metadata.len() as usize;
    if buffer.len() < remaining.min(256 << 10) {
        buffer.resize(remaining.min(256 << 10), 0);
    }
    while remaining > 0 {
        let count = buffer.len().min(remaining);
        let block = &mut buffer[..count];
        input.read_exact(block)?;
        digest.update(&*block);
        output.write_all(block)?;
        remaining -= count;
    }
    ensure!(
        input.read(&mut [0])? == 0,
        "source cache file grew during copy"
    );
    Ok(digest.finalize().into())
}

fn valid_revision(sha: &str) -> bool {
    matches!(sha.len(), 40 | 64) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub async fn checkout(
    dir: &Path,
    job: &Job,
    client: &Client,
    cache: Option<&SourceCache>,
) -> Result<Transfer> {
    let commit = &job.commit_sha;
    ensure!(
        valid_revision(commit),
        "job commit is not a valid Git revision"
    );
    let transfer = if let Some(cache) = cache.filter(|_| job.repo_id > 0)
        && let Some(entry) = cache.acquire(job.repo_id).await
    {
        entry.load(cache, dir, job, client).await?
    } else {
        fetch(dir, job, client, None).await?
    };
    git(dir, &["checkout", "--quiet", "--detach", commit], None).await?;
    Ok(transfer)
}

async fn fetch(
    dir: &Path,
    job: &Job,
    client: &Client,
    mut snapshot: Option<&mut Snapshot>,
) -> Result<Transfer> {
    let commit = &job.commit_sha;
    let init = if commit.len() == 64 {
        &["init", "-q", "--object-format=sha256"][..]
    } else {
        &["init", "-q"][..]
    };
    let bases = snapshot
        .as_ref()
        .map(|entry| entry.bases())
        .unwrap_or_default();
    let initialize = async |bases: &[&str]| -> Result<Response> {
        let (_, source) = tokio::try_join!(git(dir, init, None), client.source(job, bases))?;
        Ok(source)
    };
    let source = initialize(&bases).await.context("load job source")?;
    let warm = source.headers().contains_key(SOURCE_BASE);
    let cached = source.status() == StatusCode::NO_CONTENT;
    if let Err(error) = receive_source(dir, commit, source, snapshot.as_deref_mut()).await {
        if !warm {
            return Err(error);
        }
        fs::remove_dir_all(dir.join(".git")).await?;
        let full = initialize(&[]).await.context("reload job source")?;
        receive_source(dir, commit, full, snapshot).await?;
        return Ok(Transfer::Retry);
    }
    Ok(if cached {
        Transfer::Cached
    } else if warm {
        Transfer::Delta
    } else {
        Transfer::Full
    })
}

async fn receive_source(
    dir: &Path,
    commit: &str,
    source: Response,
    mut slot: Option<&mut Snapshot>,
) -> Result<()> {
    if let Some(snapshot) = slot.as_deref_mut() {
        if let Some(base) = source.headers().get(SOURCE_BASE) {
            snapshot.restore_base(dir, base.to_str()?).await?;
        } else {
            snapshot.clear();
        }
    }
    if source.status() == StatusCode::OK {
        let stream = source
            .bytes_stream()
            .map_err(|error| std::io::Error::other(error.without_url()));
        let pack = index_pack(dir, &mut StreamReader::new(stream)).await?;
        if let Some(snapshot) = slot {
            verify_source(dir, commit).await?;
            if snapshot.append(dir, commit, &pack).await.is_err() {
                snapshot.clear();
            }
        }
    }
    Ok(())
}

async fn verify_source(dir: &Path, commit: &str) -> Result<()> {
    let unreachable = git(
        dir,
        &[
            "fsck",
            "--connectivity-only",
            "--no-reflogs",
            "--unreachable",
            commit,
        ],
        None,
    )
    .await?;
    ensure!(unreachable.is_empty(), "unexpected objects in Git source");
    Ok(())
}

type Input<'a> = &'a mut (dyn AsyncRead + Unpin + Send);

async fn index_pack(dir: &Path, source: Input<'_>) -> Result<String> {
    git(dir, &["index-pack", "--stdin", "--strict"], Some(source)).await
}

async fn git(dir: &Path, args: &[&str], source: Option<Input<'_>>) -> Result<String> {
    static GIT: tokio::sync::OnceCell<std::path::PathBuf> = tokio::sync::OnceCell::const_new();
    let executable = GIT
        .get_or_try_init(|| async { tokio::task::spawn_blocking(|| crate::find_cli("git")).await? })
        .await?;
    let mut command = Command::new(executable);
    command
        .args(args)
        .current_dir(dir)
        .env_clear()
        .env("PATH", env::var_os("PATH").unwrap_or_default())
        .env("HOME", dir.parent().context("checkout has no parent")?)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(if source.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    let mut child = command
        .spawn()
        .with_context(|| format!("start git {}", args[0]))?;
    let input = child.stdin.take();
    let write = async {
        if let (Some(source), Some(mut input)) = (source, input) {
            tokio::io::copy(source, &mut input).await?;
            input.shutdown().await?;
        }
        Ok::<_, anyhow::Error>(())
    };
    let (output, written) = tokio::join!(child.wait_with_output(), write);
    let output = output?;
    ensure!(
        output.status.success(),
        "git {}: {}: {}",
        args[0],
        output.status,
        String::from_utf8_lossy(&output.stderr).trim()
    );
    written.context("stream Git source pack")?;
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::fs::File;

    #[tokio::test]
    async fn cache_copy_rejects_unsafe_sources_before_creating_output() -> Result<()> {
        let from = tempfile::tempdir()?;
        let to = tempfile::tempdir()?;
        fs::create_dir(from.path().join("directory")).await?;
        fs::symlink("directory", from.path().join("alias")).await?;
        File::create(from.path().join("oversized"))
            .await?
            .set_len(MAX_BYTES + 1)
            .await?;
        for name in ["directory", "alias", "oversized"] {
            assert!(copy_file(from.path(), to.path(), name, &mut Vec::new()).is_err());
            assert!(!to.path().join(name).try_exists()?);
        }
        Ok(())
    }

    async fn commit(dir: &Path, file: &str) -> Result<String> {
        fs::write(dir.join(file), file).await?;
        git(dir, &["add", file], None).await?;
        git(
            dir,
            &[
                "-c",
                "user.name=author",
                "-c",
                "user.email=author@example.test",
                "commit",
                "-qm",
                file,
            ],
            None,
        )
        .await?;
        git(dir, &["rev-parse", "HEAD"], None).await
    }

    #[tokio::test]
    async fn cached_packs_are_independent_and_only_reuse_verified_objects() -> Result<()> {
        for format in ["--object-format=sha1", "--object-format=sha256"] {
            let root = tempfile::tempdir()?;
            let repo = tempfile::tempdir_in(root.path())?;
            let repo = repo.path();
            git(repo, &["init", "-q", format], None).await?;
            let mut snapshot = Snapshot::default();
            let base = commit(repo, "one").await?;
            let tip = commit(repo, "two").await?;
            for (oid, revisions) in [
                (&base, format!("{base}\n")),
                (&tip, format!("{tip}\n^{base}\n")),
            ] {
                let hash = git(
                    repo,
                    &["pack-objects", "--revs", "source"],
                    Some(&mut revisions.as_bytes()),
                )
                .await?;
                let mut pack = File::open(repo.join(format!("source-{hash}.pack"))).await?;
                let job = tempfile::tempdir_in(root.path())?;
                let dir = job.path().join("checkout");
                fs::create_dir(&dir).await?;
                git(&dir, &["init", "-q", format], None).await?;
                let objects = dir.join(".git/objects/pack");
                snapshot.restore(&objects).await?;
                let output = index_pack(&dir, &mut pack).await?;
                assert_eq!(output, format!("pack\t{hash}"));
                verify_source(&dir, oid).await?;
                if oid == &tip {
                    assert!(verify_source(&dir, &base).await.is_err());
                }
                snapshot.append(&dir, oid, &output).await?;
                assert_eq!(snapshot.bases()[0], oid);
                git(&dir, &["checkout", "--quiet", "--detach", oid], None).await?;
                assert_eq!(fs::read(dir.join("one")).await?, b"one");
                if oid == &tip {
                    assert_eq!(fs::read(dir.join("two")).await?, b"two");
                }
                let path = objects.join(format!("pack-{hash}.pack"));
                fs::remove_file(&path).await?;
                fs::write(path, "job data").await?;
            }
            assert_eq!(snapshot.packs.len(), 2);
            let cached = &snapshot.packs[0];
            fs::write(
                cached.directory.path().join(&cached.files[0].0),
                "corruption",
            )
            .await?;
            let next = tempfile::tempdir_in(root.path())?;
            assert!(snapshot.restore(next.path()).await.is_err());
        }
        Ok(())
    }

    #[tokio::test]
    async fn sibling_jobs_reuse_the_parent_without_exposing_other_tips() -> Result<()> {
        let root = tempfile::tempdir()?;
        let repo = tempfile::tempdir_in(root.path())?;
        let repo = repo.path();
        git(repo, &["init", "-q"], None).await?;
        let parent = commit(repo, "shared").await?;
        let mut snapshot = Snapshot::default();
        let mut previous: Option<(String, String)> = None;
        for file in ["one", "two", "three"] {
            git(repo, &["checkout", "--quiet", "--detach", &parent], None).await?;
            let tip = commit(repo, file).await?;
            let job = tempfile::tempdir_in(root.path())?;
            let dir = job.path().join("checkout");
            fs::create_dir(&dir).await?;
            git(&dir, &["init", "-q"], None).await?;
            let mut revisions = format!("{tip}\n");
            if let Some((last, blob)) = &previous {
                assert_eq!(snapshot.bases(), [last, &parent]);
                snapshot.restore_base(&dir, &parent).await?;
                assert!(git(&dir, &["cat-file", "-e", last], None).await.is_err());
                assert!(git(&dir, &["cat-file", "-e", blob], None).await.is_err());
                revisions.push_str(&format!("^{parent}\n"));
            }
            let hash = git(
                repo,
                &["pack-objects", "--revs", "source"],
                Some(&mut revisions.as_bytes()),
            )
            .await?;
            let mut pack = File::open(repo.join(format!("source-{hash}.pack"))).await?;
            let output = index_pack(&dir, &mut pack).await?;
            verify_source(&dir, &tip).await?;
            snapshot.append(&dir, &tip, &output).await?;
            let blob = git(repo, &["rev-parse", &format!("{tip}:{file}")], None).await?;
            previous = Some((tip, blob));
        }
        assert_eq!(snapshot.packs.len(), 2);
        Ok(())
    }

    #[tokio::test]
    async fn concurrent_checkouts_cannot_overwrite_a_newer_snapshot() {
        let cache = SourceCache::default();
        let mut slow = cache.acquire(1).await.unwrap();
        let mut fast = tokio::time::timeout(std::time::Duration::from_secs(1), cache.acquire(1))
            .await
            .unwrap()
            .unwrap();
        assert!(Arc::ptr_eq(&slow.original, &fast.original));
        fast.snapshot.parent = Some("new".into());
        fast.publish().await;
        slow.snapshot.parent = Some("old".into());
        let budget = slow.snapshot.bytes.clone();
        slow.publish().await;
        let current = cache.acquire(1).await.unwrap();
        assert_eq!(current.snapshot.parent.as_deref(), Some("new"));
        assert!(Arc::ptr_eq(&budget, &current.snapshot.bytes));
    }

    #[tokio::test]
    async fn busy_repositories_cannot_be_evicted_or_block_other_repositories() {
        let cache = SourceCache::default();
        let mut guards = Vec::new();
        for repo in 1..=MAX_REPOSITORIES {
            guards.push(cache.acquire(repo as i64).await.unwrap());
        }
        assert!(cache.acquire(99).await.is_none());
        guards.pop();
        assert!(cache.acquire(99).await.is_some());
    }
}
