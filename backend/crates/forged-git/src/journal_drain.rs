use crate::journal::{
    JOURNAL_REFS, PENDING_PREFIX, PendingRef, ReceiveUpdate, ReceivedPush, TRANSACTION_SUFFIX,
    confirm_missing, hash_result, journal_open_options, lock_pending_ref, pending_record,
    promote_pending_ref, symbolic_result, zero_oid,
};
use crate::read_process::{ReadRepository, command_for_path};
use anyhow::{Context, Result, ensure};
use fs2::FileExt;
use std::fs::{self, File, Metadata};
use std::future::Future;
use std::io::{self, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::time::Duration;
use tokio::task::spawn_blocking;
use tokio::time::timeout;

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
    mut locate_repository: Locate,
    mut apply_effects: Apply,
) -> Result<()>
where
    Repository: AsRef<Path>,
    Locate: FnMut(i64) -> Lookup,
    Lookup: Future<Output = Result<Option<Repository>>>,
    Apply: FnMut(ReceivedPush) -> Effects,
    Effects: Future<Output = Result<()>>,
{
    ensure!(directory.is_absolute(), "invalid Git journal destination");
    let paths = spawn_blocking({
        let directory = directory.to_owned();
        move || journal_paths(&directory)
    })
    .await??;

    let mut first_error = None;
    for path in paths {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let result = if name.starts_with(PENDING_PREFIX) {
            let path = path.clone();
            spawn_blocking(move || {
                if let Some(claim) = FileClaim::try_open(path)? {
                    claim.remove_if_expired()?;
                }
                Ok(())
            })
            .await?
        } else if name.ends_with(".json") || name.ends_with(".ref") {
            consume(path.clone(), &mut locate_repository, &mut apply_effects).await
        } else if name.ends_with(TRANSACTION_SUFFIX) {
            reconcile_transaction(path.clone(), &mut locate_repository).await
        } else {
            continue;
        };
        if let Err(error) = result
            && first_error.is_none()
        {
            first_error = Some(error.context(format!("push journal entry {name}")));
        }
    }
    first_error.map_or(Ok(()), Err)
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

async fn consume<Repository, Lookup, Effects>(
    path: PathBuf,
    locate_repository: &mut impl FnMut(i64) -> Lookup,
    apply_effects: &mut impl FnMut(ReceivedPush) -> Effects,
) -> Result<()>
where
    Repository: AsRef<Path>,
    Lookup: Future<Output = Result<Option<Repository>>>,
    Effects: Future<Output = Result<()>>,
{
    let Some((claim, event)) = spawn_blocking(move || -> Result<_> {
        let Some(claim) = FileClaim::try_open(path)? else {
            return Ok(None);
        };
        let event: ReceivedPush = serde_json::from_reader(BufReader::new(&claim.file))?;
        event.validate()?;
        let suffix = if event.prepared { ".ref" } else { ".json" };
        ensure!(
            claim.path.file_name().and_then(|name| name.to_str())
                == Some(&format!("{}{suffix}", event.id)),
            "push journal ID does not match its filename"
        );
        Ok(Some((claim, event)))
    })
    .await??
    else {
        return Ok(());
    };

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
    locate_repository: &mut impl FnMut(i64) -> Lookup,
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

fn transaction_claim(path: &Path) -> Result<Option<(File, PendingRef)>> {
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
    file: File,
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
            file,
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

#[derive(PartialEq, Eq)]
enum ExactRef {
    Object(String),
    Missing,
    Symbolic,
}

fn confirms_update(actual: ExactRef, update: &ReceiveUpdate) -> bool {
    match actual {
        ExactRef::Object(oid) => oid == update.after,
        ExactRef::Missing => zero_oid(&update.after),
        ExactRef::Symbolic => false,
    }
}

async fn read_exact_ref(path: &Path, reference: &str, oid_len: usize) -> Result<ExactRef> {
    let symbolic = git_output(path, &["symbolic-ref", "--quiet", reference]).await?;
    if symbolic_result(&symbolic)? {
        return Ok(ExactRef::Symbolic);
    }
    let hash = git_output(path, &["show-ref", "--verify", "--hash", reference]).await?;
    if let Some(oid) = hash_result(&hash, oid_len)? {
        return Ok(ExactRef::Object(oid));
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
