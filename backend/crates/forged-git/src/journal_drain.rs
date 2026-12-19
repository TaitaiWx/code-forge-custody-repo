use crate::exact_ref::{self, ExactRef};
use crate::journal::{
    JOURNAL_REFS, JournalLock, PENDING_PREFIX, PendingRef, ReceiveUpdate, ReceivedPush,
    TRANSACTION_SUFFIX, confirm_missing, journal_open_options, lock_pending_ref, pending_record,
    promote_pending_ref, symbolic_result, zero_oid,
};
use crate::read_process::{ReadRepository, command_for_path};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use futures_util::{StreamExt, stream::FuturesUnordered};
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{self, File, Metadata};
use std::future::Future;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

pub(crate) static PUSH_RECEIVED: tokio::sync::Notify = tokio::sync::Notify::const_new();

pub async fn wait_for_push() {
    PUSH_RECEIVED.notified().await;
}

const UNCONFIRMED_TTL: Duration = Duration::from_secs(24 * 60 * 60);
const GIT_TIMEOUT: Duration = Duration::from_secs(3);

impl AsRef<Path> for ReadRepository {
    fn as_ref(&self) -> &Path {
        &self.path
    }
}

/// Make one pass through the push journal. A repository
/// lookup returns `None` for a deleted or nonexistent repository ID. Return
/// an error for transient lookup or storage failures. A [`ReadRepository`]
/// lookup result pins the location while a Git receipt is inspected or removed.
///
/// Successful effects acknowledge the record. Returning an error leaves it
/// available for retry. Effects must be idempotent by journal ID and update.
/// Dropping this future releases the active claim. Work
/// already committed to a filesystem operation may finish after cancellation.
pub async fn drain_push_journal<Repository, Locate, Apply, Lookup, Effects>(
    directory: &Path,
    locate_repository: Locate,
    apply_effects: Apply,
) -> Result<()>
where
    Repository: AsRef<Path>,
    Locate: Fn(i64) -> Lookup,
    Lookup: Future<Output = Result<Option<Repository>>>,
    Apply: Fn(ReceivedPush) -> Effects,
    Effects: Future<Output = Result<()>>,
{
    ensure!(directory.is_absolute(), "invalid Git journal destination");
    let scan = || {
        let directory = directory.to_owned();
        spawn_blocking(move || journal_paths(&directory).map(journal_lanes))
    };
    let mut pending = JournalQueue::default();
    pending.extend(scan().await??);
    let limit = std::thread::available_parallelism()
        .map_or(4, usize::from)
        .clamp(4, 8);
    let mut work = FuturesUnordered::new();
    let mut first_error = None;
    let locate = &locate_repository;
    let apply = &apply_effects;
    let refresh = async || {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let _ = timeout(Duration::from_millis(900), wait_for_push()).await;
        scan().await
    };
    let mut next = std::pin::pin!(refresh());
    loop {
        while work.len() < limit
            && let Some((lane, path)) = pending.start()
        {
            work.push(async move {
                let result = async {
                    if let Some((claim, event)) = prepare_entry(&path, locate).await? {
                        consume(claim, event, locate, apply).await?;
                    }
                    Ok::<_, anyhow::Error>(())
                }
                .await
                .with_context(|| format!("push journal entry {}", path.display()));
                (lane, result)
            });
        }
        if work.is_empty() {
            break;
        }
        tokio::select! {
            Some((lane, result)) = work.next() => {
                pending.finish(lane);
                if let Err(error) = result {
                    first_error.get_or_insert(error);
                }
            }
            paths = &mut next, if work.len() < limit => {
                pending.extend(paths??);
                next.set(refresh());
            }
        }
    }
    first_error.map_or(Ok(()), Err)
}

#[derive(Clone, Eq, Hash, PartialEq)]
enum Lane {
    Repository(Option<i64>),
    Transaction(PathBuf),
}

#[derive(Default)]
struct JournalQueue {
    ready: VecDeque<Lane>,
    lanes: HashMap<Lane, VecDeque<PathBuf>>,
    seen: HashSet<PathBuf>,
}

impl JournalQueue {
    fn extend(&mut self, entries: Vec<(Lane, PathBuf)>) {
        let mut live = HashSet::with_capacity(entries.len());
        for (lane, path) in entries {
            if !self.seen.contains(&path) {
                self.lanes
                    .entry(lane.clone())
                    .or_insert_with(|| {
                        self.ready.push_back(lane);
                        VecDeque::new()
                    })
                    .push_back(path.clone());
            }
            live.insert(path);
        }
        self.seen = live;
    }

    fn start(&mut self) -> Option<(Lane, PathBuf)> {
        let lane = self.ready.pop_front()?;
        let path = self.lanes.get_mut(&lane)?.pop_front()?;
        Some((lane, path))
    }

    fn finish(&mut self, lane: Lane) {
        if self.lanes[&lane].is_empty() {
            self.lanes.remove(&lane);
        } else {
            self.ready.push_back(lane);
        }
    }
}

fn journal_lanes(paths: Vec<PathBuf>) -> Vec<(Lane, PathBuf)> {
    let mut entries = Vec::with_capacity(paths.len());
    for path in paths {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        if name.starts_with(PENDING_PREFIX) || name.ends_with(TRANSACTION_SUFFIX) {
            entries.push((Lane::Transaction(path.clone()), path));
        } else if name.ends_with(".json") || name.ends_with(".ref") {
            let repo = repository_hint(&path).or_else(|| {
                #[derive(serde::Deserialize)]
                struct Header {
                    #[serde(rename = "RepoID")]
                    repo_id: i64,
                }
                let file = journal_open_options().read(true).open(&path).ok()?;
                serde_json::from_reader::<_, Header>(BufReader::new(file))
                    .ok()
                    .map(|header| header.repo_id)
            });
            entries.push((Lane::Repository(repo), path));
        }
    }
    entries
}

fn repository_hint(path: &Path) -> Option<i64> {
    path.file_stem()?
        .to_str()?
        .rsplit_once("-r")?
        .1
        .parse()
        .ok()
}

async fn prepare_entry<Repository, Lookup>(
    path: &Path,
    locate: &impl Fn(i64) -> Lookup,
) -> Result<Option<(FileClaim, ReceivedPush)>>
where
    Repository: AsRef<Path>,
    Lookup: Future<Output = Result<Option<Repository>>>,
{
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return Ok(None);
    };
    let path = path.to_owned();
    if name.starts_with(PENDING_PREFIX) {
        return spawn_blocking(move || {
            if let Some(claim) = FileClaim::try_open(path)? {
                claim.remove_if_expired()?;
            }
            Ok(None)
        })
        .await?;
    }
    if name.ends_with(TRANSACTION_SUFFIX) {
        reconcile_transaction(path, locate).await?;
        return Ok(None);
    }
    if !name.ends_with(".json") && !name.ends_with(".ref") {
        return Ok(None);
    }
    spawn_blocking(move || {
        let Some(claim) = FileClaim::try_open(path)? else {
            return Ok(None);
        };
        let event: ReceivedPush = serde_json::from_reader(BufReader::new(&claim.file.0))?;
        event.validate()?;
        ensure!(
            repository_hint(&claim.path).is_none_or(|id| id == event.repo_id),
            "push journal repository does not match its filename"
        );
        let suffix = if event.prepared { ".ref" } else { ".json" };
        ensure!(
            claim.path.file_name().and_then(|name| name.to_str())
                == Some(&format!("{}{suffix}", event.id)),
            "push journal ID does not match its filename"
        );
        Ok(Some((claim, event)))
    })
    .await?
}

fn journal_paths(directory: &Path) -> Result<Vec<PathBuf>> {
    ensure!(
        fs::symlink_metadata(directory)?.is_dir(),
        "invalid Git journal directory"
    );
    let mut paths = Vec::new();
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        if entry.file_type()?.is_file() {
            paths.push(entry.path());
        }
    }
    paths.sort_unstable();
    Ok(paths)
}

#[tokio::test]
async fn late_push_does_not_wait_for_an_unrelated_repository() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let push = |repo| {
        let update = format!("{} {} refs/heads/main\n", "0".repeat(40), "a".repeat(40));
        crate::record_received_push(directory.path(), repo, "author", update.as_bytes())
    };
    push(1)?;
    let entered = &tokio::sync::Notify::new();
    let release = &tokio::sync::Notify::new();
    let pass = drain_push_journal(
        directory.path(),
        |_| async { Ok(None::<PathBuf>) },
        |event| async move {
            if event.repo_id == 1 {
                entered.notify_one();
                release.notified().await;
            } else {
                release.notify_one();
            }
            Ok(())
        },
    );
    let publish = async {
        entered.notified().await;
        push(2)?;
        PUSH_RECEIVED.notify_one();
        Ok::<_, anyhow::Error>(())
    };
    timeout(Duration::from_secs(3), async {
        tokio::try_join!(pass, publish)
    })
    .await??;
    assert!(journal_paths(directory.path())?.is_empty());
    Ok(())
}

#[tokio::test]
async fn independent_pushes_progress_while_one_repository_waits() -> Result<()> {
    let directory = tempfile::tempdir()?;
    let backlog = (0..12).map(|n| (1, format!("queued-{n}")));
    for (id, branch) in [(1, "first".to_owned())]
        .into_iter()
        .chain(backlog)
        .chain([(2, "independent".to_owned())])
    {
        let update = format!(
            "{} {} refs/heads/{branch}\n",
            "0".repeat(40),
            "a".repeat(40)
        );
        crate::record_received_push(directory.path(), id, &branch, update.as_bytes())?;
    }
    let concurrent = &tokio::sync::Barrier::new(2);
    let seen = &std::sync::Mutex::new(Vec::new());
    let pass = drain_push_journal(
        directory.path(),
        |_| async { Ok(None::<PathBuf>) },
        |event| async move {
            if matches!(event.pusher.as_str(), "first" | "independent") {
                timeout(Duration::from_secs(3), concurrent.wait()).await?;
            }
            if event.repo_id == 1 {
                seen.lock().unwrap().push(event.pusher);
            }
            Ok(())
        },
    );
    pass.await?;
    let expected = std::iter::once("first".to_owned())
        .chain((0..12).map(|n| format!("queued-{n}")))
        .collect::<Vec<_>>();
    assert_eq!(*seen.lock().unwrap(), expected);
    assert!(journal_paths(directory.path())?.is_empty());
    Ok(())
}

async fn consume<Repository, Lookup, Effects>(
    claim: FileClaim,
    event: ReceivedPush,
    locate_repository: &impl Fn(i64) -> Lookup,
    apply_effects: &impl Fn(ReceivedPush) -> Effects,
) -> Result<()>
where
    Repository: AsRef<Path>,
    Lookup: Future<Output = Result<Option<Repository>>>,
    Effects: Future<Output = Result<()>>,
{
    let publication = if event.prepared {
        let Some(repository) = locate_repository(event.repo_id).await? else {
            return spawn_blocking(move || claim.remove()).await?;
        };
        let receipt = format!("{JOURNAL_REFS}{}", event.id);
        let update = &event.updates[0];
        let expected = if zero_oid(&update.after) {
            &update.before
        } else {
            &update.after
        };
        let actual = read_exact_ref(repository.as_ref(), &receipt, expected.len()).await?;
        if actual != ExactRef::Object(expected.clone()) {
            return spawn_blocking(move || claim.remove_if_expired()).await?;
        }
        Some((repository, receipt, expected.clone()))
    } else {
        None
    };

    apply_effects(event).await?;
    if let Some((repository, receipt, expected)) = publication {
        let output = git_output(
            repository.as_ref(),
            &["update-ref", "--no-deref", "-d", &receipt, &expected],
        )
        .await?;
        ensure!(
            output.status.success(),
            "could not delete Git publication receipt: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    spawn_blocking(move || claim.remove()).await??;
    Ok(())
}

async fn reconcile_transaction<Repository, Lookup>(
    path: PathBuf,
    locate_repository: &impl Fn(i64) -> Lookup,
) -> Result<()>
where
    Repository: AsRef<Path>,
    Lookup: Future<Output = Result<Option<Repository>>>,
{
    let Some(snapshot) = spawn_blocking({
        let path = path.clone();
        move || -> Result<_> { Ok(transaction_claim(&path)?.map(|(_, record)| record)) }
    })
    .await??
    else {
        return Ok(());
    };

    // Repository moves must finish their database work outside the hook lock.
    let repository = locate_repository(snapshot.push.repo_id).await?;
    let Some((lock, record)) = spawn_blocking({
        let path = path.clone();
        move || transaction_claim(&path)
    })
    .await??
    else {
        return Ok(());
    };
    if record.push.id != snapshot.push.id {
        return Ok(());
    }

    let mut confirmed = false;
    let mut expired = repository.is_none();
    if let Some(repository) = repository.as_ref() {
        let update = &record.push.updates[0];
        let actual = read_exact_ref(repository.as_ref(), &update.name, update.after.len()).await?;
        confirmed = confirms_update(actual, update);
        expired = std::time::Duration::try_from(jiff::Timestamp::now() - record.push.at)
            .is_ok_and(|age| age > UNCONFIRMED_TTL);
    }
    spawn_blocking(move || {
        let _lock = lock;
        let directory = journal_parent(&path)?;
        if confirmed {
            promote_pending_ref(directory, &path, &record.push.id)?;
        } else if expired {
            remove_journal_file(&path)?;
        }
        Ok(())
    })
    .await?
}

fn transaction_claim(path: &Path) -> Result<Option<(JournalLock, PendingRef)>> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .context("invalid ref journal filename")?;
    let Some(lock) = lock_pending_ref(journal_parent(path)?, name, false)? else {
        return Ok(None);
    };
    Ok(pending_record(path, name)?.map(|record| (lock, record)))
}

struct FileClaim {
    path: PathBuf,
    file: JournalLock,
    metadata: Metadata,
}

impl FileClaim {
    fn try_open(path: PathBuf) -> Result<Option<Self>> {
        let file = match journal_open_options().read(true).write(true).open(&path) {
            Ok(file) => file,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("open Git journal entry"),
        };
        // Acquire LOCK_EX|LOCK_NB on the journal file and verify that its
        // path still resolves to the locked inode after a competing claim or rename.
        match FileExt::try_lock_exclusive(&file) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error).context("claim Git journal entry"),
        }
        let metadata = file.metadata()?;
        ensure!(metadata.is_file(), "invalid Git journal entry type");
        let claim = Self {
            path,
            file: JournalLock(file),
            metadata,
        };
        Ok(claim.is_current()?.then_some(claim))
    }

    fn is_current(&self) -> Result<bool> {
        let current = match fs::symlink_metadata(&self.path) {
            Ok(current) => current,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
            Err(error) => return Err(error.into()),
        };
        if !current.is_file() {
            return Ok(false);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            Ok(current.dev() == self.metadata.dev() && current.ino() == self.metadata.ino())
        }
        #[cfg(not(unix))]
        Ok(current.created()? == self.metadata.created()?)
    }

    fn remove_if_expired(&self) -> Result<()> {
        if self
            .metadata
            .modified()?
            .elapsed()
            .is_ok_and(|age| age > UNCONFIRMED_TTL)
        {
            self.remove()?;
        }
        Ok(())
    }

    fn remove(&self) -> Result<()> {
        if self.is_current()? {
            remove_journal_file(&self.path)?;
        }
        Ok(())
    }
}

fn remove_journal_file(path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(File::open(journal_parent(path)?)?.sync_all()?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error).context("remove Git journal entry"),
    }
}

fn journal_parent(path: &Path) -> Result<&Path> {
    path.parent().context("Git journal entry has no directory")
}

fn confirms_update(actual: ExactRef, update: &ReceiveUpdate) -> bool {
    match actual {
        ExactRef::Object(oid) => oid == update.after,
        ExactRef::Missing => zero_oid(&update.after),
        ExactRef::Symbolic => false,
    }
}

async fn read_exact_ref(path: &Path, reference: &str, oid_len: usize) -> Result<ExactRef> {
    let output = git_output(path, &exact_ref::query(reference)?).await?;
    let value = ExactRef::checked(&output, reference, oid_len)?;
    if value != ExactRef::Missing {
        return Ok(value);
    }
    let symbolic = git_output(path, &["symbolic-ref", "--quiet", reference]).await?;
    if symbolic_result(&symbolic)? {
        return Ok(ExactRef::Symbolic);
    }
    let exists = git_output(path, &["show-ref", "--verify", "--quiet", reference]).await?;
    confirm_missing(&exists)?;
    Ok(ExactRef::Missing)
}

async fn git_output(path: &Path, args: &[&str]) -> Result<Output> {
    ensure!(path.is_absolute(), "invalid Git repository location");
    let mut command = command_for_path(path);
    command
        .args(["-c", "core.hooksPath=/dev/null"])
        .args(args)
        .stderr(Stdio::piped());
    timeout(GIT_TIMEOUT, command.output())
        .await
        .with_context(|| format!("git {} timed out", args[0]))?
        .with_context(|| format!("run git {}", args[0]))
}
