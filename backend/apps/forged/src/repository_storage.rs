use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result, ensure};
use forged_git::{ReadRepository, RepositoryPublication};
use forged_store::{
    PendingRepository, ReadableRepository, Repository, StorageMaintenanceJob, Store,
};
use jiff::{SignedDuration, Timestamp};
use tokio::{
    io::AsyncReadExt,
    sync::{OnceCell, mpsc},
};
use tokio_util::sync::CancellationToken;

pub(crate) async fn commit_publication(
    pending: PendingRepository,
    publication: RepositoryPublication,
) -> Result<ReadableRepository> {
    let repository = pending.commit().await?;
    if let Err(error) = publication.complete(true).await {
        eprintln!(
            "repository {} committed, publication cleanup pending: {error:#}",
            repository.id
        );
    }
    Ok(repository)
}

pub(crate) async fn recover_publications(store: Store, root: PathBuf, stop: CancellationToken) {
    let mut tick = tokio::time::interval(Duration::from_secs(30));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            biased;
            _ = stop.cancelled() => return,
            _ = tick.tick() => (),
        }
        let scan_root = root.clone();
        let pending = tokio::task::spawn_blocking(move || {
            forged_git::pending_repository_publications(&scan_root)
        })
        .await
        .context("join repository publication scan")
        .and_then(|result| result);
        match pending {
            Ok(ids) => {
                for id in ids {
                    if stop.is_cancelled() {
                        return;
                    }
                    if let Err(error) = recover_publication(&store, &root, id).await {
                        eprintln!("repository {id} publication recovery failed: {error:#}");
                    }
                }
            }
            Err(error) => eprintln!("could not scan pending repository publications: {error:#}"),
        }
    }
}

async fn recover_publication(store: &Store, root: &Path, id: i64) -> Result<()> {
    let root = root.to_owned();
    let publication =
        tokio::task::spawn_blocking(move || forged_git::claim_repository_publication(&root, id))
            .await
            .context("join repository publication claim")??;
    if let Some(publication) = publication {
        // The location lock excludes a live publisher. The catalog check also
        // waits for a commit whose client disconnected before receiving its result.
        let catalog_exists = store.repository_row_exists(id).await?;
        publication.complete(catalog_exists).await?;
    }
    Ok(())
}

pub(crate) async fn open_repository(
    store: &Store,
    root: &Path,
    id: i64,
) -> Result<Option<(Repository, ReadRepository)>> {
    let lock = forged_git::lock_repository_for_read(root, id, Duration::from_secs(5)).await?;
    let Some(repo) = store.repository_by_id(id).await? else {
        return Ok(None);
    };
    let git = lock
        .open(&repo.namespace, &repo.name)
        .await?
        .context("active Git repository is unavailable")?;
    Ok(Some((repo, git)))
}

type Check = (i64, Arc<OnceCell<()>>);

pub(crate) struct IntegrityQueue {
    pending: forged_concurrency::Batches<i64, OnceCell<()>>,
    sender: mpsc::Sender<Check>,
}

impl IntegrityQueue {
    pub(crate) fn channel(capacity: usize) -> (Self, mpsc::Receiver<Check>) {
        let (sender, receiver) = mpsc::channel(capacity);
        (
            Self {
                pending: Default::default(),
                sender,
            },
            receiver,
        )
    }

    pub(crate) async fn send(&self, id: i64) -> Result<()> {
        let check = self.pending.join(id);
        check
            .get_or_try_init(|| self.sender.send((id, Arc::clone(&check))))
            .await
            .context("queue Git integrity check")?;
        Ok(())
    }

    fn start(&self, (id, check): Check) -> i64 {
        self.pending.seal(&id, &check);
        id
    }
}

pub(crate) async fn run_integrity_checks(
    store: &Store,
    root: &Path,
    pending: &IntegrityQueue,
    mut queue: mpsc::Receiver<Check>,
    shutdown: &CancellationToken,
) {
    let mut batch = Vec::with_capacity(queue.max_capacity());
    loop {
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = integrity_batch(&mut queue, &mut batch) => {}
        }
        if batch.is_empty() {
            break;
        }
        for check in batch.drain(..) {
            let id = pending.start(check);
            let result = tokio::select! {
                _ = shutdown.cancelled() => return,
                result = inspect(store, root, id) => result,
            };
            if let Err(error) = result {
                eprintln!("repository {id} integrity check unavailable: {error:#}");
            }
        }
    }
}

async fn integrity_batch(queue: &mut mpsc::Receiver<Check>, batch: &mut Vec<Check>) {
    forged_concurrency::receive_batch(queue, batch, Duration::from_millis(500)).await;
}

async fn inspect(store: &Store, root: &Path, id: i64) -> Result<()> {
    let Some((_, git)) = open_repository(store, root, id).await? else {
        return Ok(());
    };
    if let Some(baseline) = store.repository_size(id).await?
        && let Err(error) = reconcile_size(store, &git, id, baseline).await
    {
        eprintln!("repository {id} size measurement unavailable: {error:#}");
    }
    let started = format!("{:.0}", Timestamp::now());
    let (ok, note) = match tokio::time::timeout(Duration::from_secs(120), fsck(&git)).await {
        Ok(result) => result?,
        Err(_) => (false, "Git integrity check timed out".into()),
    };
    store.record_push_fsck(id, &started, ok, &note).await
}

async fn reconcile_size(
    store: &Store,
    git: &ReadRepository,
    id: i64,
    baseline: i64,
) -> Result<bool> {
    let path = git.as_ref().to_owned();
    let bytes = tokio::task::spawn_blocking(move || repository_bytes(&path))
        .await
        .context("join Git repository size measurement")??;
    store.reconcile_repository_size(id, baseline, bytes).await
}

pub(crate) async fn refresh_sizes_if_due(
    store: &Store,
    root: &Path,
    at: Timestamp,
    stop: &CancellationToken,
) -> Result<()> {
    let kind = StorageMaintenanceJob::RepositorySize;
    if !store
        .storage_maintenance_due(kind, at - SignedDuration::from_hours(6))
        .await?
    {
        return Ok(());
    }
    let job = store.start_storage_maintenance(kind).await?;
    let mut counts = SizeRefresh::default();
    let result = counts.refresh(store, root, stop).await;
    let mut notes = format!(
        "measured {} of {} repositories; {} failed",
        counts.measured, counts.seen, counts.failed
    );
    if let Err(error) = &result {
        notes.push_str(&format!("; refresh interrupted: {error}"));
    }
    store
        .finish_storage_maintenance(
            kind,
            job,
            result.is_ok() && counts.failed == 0,
            counts.seen,
            counts.measured,
            &notes,
        )
        .await?;
    result
}

#[derive(Default)]
struct SizeRefresh {
    seen: i64,
    measured: i64,
    failed: i64,
}

impl SizeRefresh {
    async fn refresh(
        &mut self,
        store: &Store,
        root: &Path,
        stop: &CancellationToken,
    ) -> Result<()> {
        let through = store.latest_repository_id().await?;
        let mut after = 0;
        while after < through {
            ensure!(!stop.is_cancelled(), "repository size refresh interrupted");
            let page = store.repositories_after(after, 128).await?;
            if page.is_empty() {
                break;
            }
            for repo in page {
                ensure!(!stop.is_cancelled(), "repository size refresh interrupted");
                if repo.id > through {
                    return Ok(());
                }
                after = repo.id;
                self.seen += 1;
                let result = tokio::select! {
                    _ = stop.cancelled() => anyhow::bail!("repository maintenance interrupted"),
                    result = refresh_repository_size(store, root, repo.id) => result,
                };
                match result {
                    Ok(true) => self.measured += 1,
                    Ok(false) => {}
                    Err(error) => {
                        self.failed += 1;
                        if self.failed == 1 {
                            eprintln!("repository {after} size refresh failed: {error:#}");
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

async fn refresh_repository_size(store: &Store, root: &Path, id: i64) -> Result<bool> {
    let Some((_, git)) = open_repository(store, root, id).await? else {
        return Ok(false);
    };
    let Some(baseline) = store.repository_size(id).await? else {
        return Ok(false);
    };
    let indexes = git.maintain_indexes().await;
    let measured = reconcile_size(store, &git, id, baseline).await?;
    indexes?;
    Ok(measured)
}

async fn fsck(repo: &ReadRepository) -> Result<(bool, String)> {
    let mut process = repo.spawn_fsck()?;
    let stdout = process
        .take_stdout()
        .context("git fsck stdout unavailable")?;
    let stderr = process
        .take_stderr()
        .context("git fsck stderr unavailable")?;
    let (stdout, stderr, status) =
        tokio::try_join!(capture(stdout), capture(stderr), process.wait())?;
    let mut diagnostics = Vec::new();
    if !status.success() {
        diagnostics.extend_from_slice(format!("git fsck exited with {status}\n").as_bytes());
    }
    diagnostics.extend(stdout);
    diagnostics.extend(stderr);
    Ok((
        status.success(),
        String::from_utf8_lossy(&diagnostics)
            .replace('\0', "")
            .trim()
            .to_owned(),
    ))
}

async fn capture(mut stream: impl AsyncReadExt + Unpin) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    (&mut stream).take(8 * 1024).read_to_end(&mut bytes).await?;
    // Keep draining to let fsck finish, even when the report is truncated.
    tokio::io::copy(&mut stream, &mut tokio::io::sink()).await?;
    Ok(bytes)
}

pub(crate) fn repository_bytes(repository: &Path) -> Result<i64> {
    let mut directories = vec![repository.to_owned()];
    let mut total = 0_i64;
    while let Some(directory) = directories.pop() {
        let entries = match fs::read_dir(&directory) {
            Ok(entries) => entries,
            Err(error) if error.kind() == io::ErrorKind::NotFound && directory != repository => {
                continue;
            }
            Err(error) => return Err(error.into()),
        };
        for entry in entries {
            let entry = entry?;
            let metadata = match entry.metadata() {
                Ok(metadata) => metadata,
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error.into()),
            };
            if metadata.is_dir() {
                directories.push(entry.path());
            } else if metadata.is_file() {
                total = total
                    .checked_add(i64::try_from(metadata.len())?)
                    .context("Git storage size overflow")?;
            }
        }
    }
    Ok(total)
}

#[tokio::test]
async fn repeated_pushes_do_not_exhaust_the_integrity_queue() {
    let (tx, mut rx) = IntegrityQueue::channel(2);
    for _ in 0..2 {
        tx.send(7).await.unwrap();
    }
    assert_eq!(rx.len(), 1);
    tx.send(8).await.unwrap();
    assert_eq!(rx.len(), 2);
    let check = rx.recv().await.unwrap();
    tx.send(7).await.unwrap();
    assert_eq!(rx.len(), 1);
    assert_eq!(tx.start(check), 7);
    tx.send(7).await.unwrap();
    assert_eq!(tx.start(rx.try_recv().unwrap()), 8);
    assert_eq!(tx.start(rx.try_recv().unwrap()), 7);
}

#[tokio::test]
async fn interrupted_integrity_admission_keeps_later_checks_eligible() {
    let (tx, mut rx) = IntegrityQueue::channel(1);
    tx.send(1).await.unwrap();
    tokio::select! {
        biased;
        _ = tx.send(2) => panic!("queue exceeded capacity"),
        _ = std::future::ready(()) => {}
    }
    assert_eq!(tx.start(rx.try_recv().unwrap()), 1);
    let (a, b) = tokio::join!(tx.send(2), tx.send(2));
    a.unwrap();
    b.unwrap();
    assert_eq!(tx.start(rx.try_recv().unwrap()), 2);
    assert!(rx.is_empty());
    drop(rx);
    assert!(tx.send(2).await.is_err());
}

#[tokio::test]
async fn integrity_batch_coalesces_repositories_but_keeps_later_pushes() {
    let (tx, mut rx) = IntegrityQueue::channel(3);
    for repo in [7, 3, 7, 3, 3, 5, 7, 3] {
        tx.send(repo).await.unwrap();
    }
    let mut batch = Vec::new();
    integrity_batch(&mut rx, &mut batch).await;
    assert_eq!(
        batch
            .drain(..)
            .map(|check| tx.start(check))
            .collect::<Vec<_>>(),
        [7, 3, 5]
    );
    tx.send(7).await.unwrap();
    drop(tx);
    integrity_batch(&mut rx, &mut batch).await;
    assert_eq!(batch.len(), 1);
    assert_eq!(batch[0].0, 7);
    integrity_batch(&mut rx, &mut batch).await;
    assert!(batch.is_empty());
}
