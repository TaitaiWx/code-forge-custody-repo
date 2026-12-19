use crate::exact_ref::{self, ExactRef};
use crate::{git, nofollow_options};
use anyhow::{Context, Result, bail, ensure};
use fs2::FileExt;
use jiff::Timestamp;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Output;
use tempfile::Builder;

#[path = "journal_native.rs"]
mod direct;

pub(crate) use direct::{confirm_direct_publication, stage_direct_intent};

pub(crate) const JOURNAL_REFS: &str = "refs/forged/outbox/";
pub(crate) const PENDING_PREFIX: &str = ".pending-";
pub(crate) const TRANSACTION_SUFFIX: &str = ".txn";
const LINE_BYTES: u64 = 64 * 1024;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Prepared,
    Committed,
    Aborted,
}

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "PascalCase")]
pub struct ReceiveUpdate {
    pub name: String,
    pub before: String,
    pub after: String,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub verify_ref: String,
    #[serde(
        rename = "VerifySHA",
        default,
        skip_serializing_if = "String::is_empty"
    )]
    pub verify_sha: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct ReceivedPush {
    #[serde(rename = "ID")]
    pub id: String,
    #[serde(rename = "RepoID")]
    pub repo_id: i64,
    pub pusher: String,
    pub at: Timestamp,
    pub updates: Vec<ReceiveUpdate>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub prepared: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub merge: Option<RecordedMerge>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initialization: Option<RecordedInitialization>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct RecordedInitialization {
    pub previous_default: String,
    pub filename: String,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
pub struct RecordedMerge {
    #[serde(rename = "PRID")]
    pub pr_id: i64,
    pub auto: bool,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub queue_entry: i64,
    pub payload: Box<serde_json::value::RawValue>,
}

fn is_zero(value: &i64) -> bool {
    *value == 0
}

#[derive(Serialize)]
pub(crate) struct PendingRef {
    #[serde(flatten)]
    pub(crate) push: ReceivedPush,
    #[serde(rename = "ReceiveID")]
    receive_id: String,
}

impl<'de> Deserialize<'de> for PendingRef {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Receipt {
            #[serde(rename = "ReceiveID")]
            receive_id: String,
        }

        // Serde's flatten buffers fields and loses the raw JSON needed by
        // RecordedMerge::payload. Read the flattened wire record as JSON first.
        let record = Box::<serde_json::value::RawValue>::deserialize(deserializer)?;
        let push = serde_json::from_str(record.get()).map_err(serde::de::Error::custom)?;
        let Receipt { receive_id } =
            serde_json::from_str(record.get()).map_err(serde::de::Error::custom)?;
        Ok(Self { push, receive_id })
    }
}

pub fn record_received_push(
    directory: &Path,
    repo_id: i64,
    pusher: &str,
    input: impl BufRead,
) -> Result<()> {
    check_destination(directory, repo_id)?;
    let updates = parse_received_updates(input)?;
    if !updates.is_empty() {
        let event = new_event(repo_id, pusher, updates)?;
        drop(persist_locked(
            directory,
            &format!("{}.json", event.id),
            &event,
        )?);
    }
    Ok(())
}

pub fn record_ref_transaction(
    directory: &Path,
    repo_path: &Path,
    phase: Phase,
    receive_id: &str,
    repo_id: i64,
    pusher: &str,
    input: impl BufRead,
) -> Result<()> {
    check_destination(directory, repo_id)?;
    for update in parse_updates(input, true)? {
        let filename = pending_filename(repo_id, &update.name);
        let _lock = lock_pending_ref(directory, &filename, true)?;
        let pending_path = directory.join(&filename);
        let previous = pending_record(&pending_path, &filename)?;
        if phase != Phase::Prepared
            && previous.as_ref().is_none_or(|event| {
                event.receive_id != receive_id || event.push.updates[0] != update
            })
        {
            continue;
        }
        let current = if previous.is_none() && !zero_oid(&update.after) {
            inspect_ref(repo_path, &update)?.direct()
        } else {
            read_ref(repo_path, &update)?
        };
        if let Some(previous) = previous {
            if current.as_deref() == Some(&previous.push.updates[0].after) {
                promote_pending_ref(directory, &pending_path, &previous.push.id)?;
            } else if phase == Phase::Aborted
                || (phase == Phase::Prepared && previous.receive_id != receive_id)
            {
                fs::remove_file(&pending_path)?;
                File::open(directory)?.sync_all()?;
            } else {
                // The same receive-pack can make a second callback while
                // deleting a packed reference.
                continue;
            }
        }
        if phase == Phase::Prepared
            && !receive_id.is_empty()
            && current.as_deref() != Some(&update.after)
        {
            let event = PendingRef {
                push: new_event(repo_id, pusher, vec![update])?,
                receive_id: receive_id.to_owned(),
            };
            drop(persist_locked(directory, &filename, &event)?);
        }
    }
    Ok(())
}

fn check_destination(directory: &Path, repo_id: i64) -> Result<()> {
    ensure!(
        directory.is_absolute() && repo_id > 0,
        "invalid Git journal destination"
    );
    Ok(())
}

pub fn parse_received_updates(input: impl BufRead) -> Result<Vec<ReceiveUpdate>> {
    parse_updates(input, false)
}

fn parse_updates(mut input: impl BufRead, ref_transaction: bool) -> Result<Vec<ReceiveUpdate>> {
    let mut updates = Vec::new();
    let mut line = Vec::new();
    loop {
        line.clear();
        let read = (&mut input)
            .take(LINE_BYTES + 1)
            .read_until(b'\n', &mut line)?;
        if read == 0 {
            return Ok(updates);
        }
        ensure!(
            read as u64 <= LINE_BYTES,
            "Git reference update line exceeds 64 KiB"
        );
        let line = std::str::from_utf8(&line)?.trim_end_matches(['\r', '\n']);
        let (before, rest) = line.split_once(' ').context("invalid Git ref update")?;
        let (after, name) = rest.split_once(' ').context("invalid Git ref update")?;
        if ref_transaction
            && (before == after
                || !name.starts_with("refs/")
                || name.starts_with(JOURNAL_REFS)
                || name.starts_with(crate::compare::PULL_REFS)
                || before.starts_with("ref:")
                || after.starts_with("ref:"))
        {
            continue;
        }
        ensure!(
            valid_object_id(before)
                && valid_object_id(after)
                && before.len() == after.len()
                && valid_ref_name(name),
            "invalid Git ref update"
        );
        if before != after {
            updates.push(ReceiveUpdate {
                name: name.to_owned(),
                before: before.to_owned(),
                after: after.to_owned(),
                verify_ref: String::new(),
                verify_sha: String::new(),
            });
        }
    }
}

pub(crate) fn valid_object_id(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn valid_ref_name(name: &str) -> bool {
    name.starts_with("refs/")
        && !name.ends_with('.')
        && !name.contains("..")
        && !name.contains("@{")
        && name
            .split('/')
            .all(|part| !part.is_empty() && !part.starts_with('.') && !part.ends_with(".lock"))
        && !name
            .bytes()
            .any(|byte| byte.is_ascii_control() || b" ~^:?*[\\".contains(&byte))
}

fn pending_filename(repo_id: i64, reference: &str) -> String {
    let key = Sha256::digest(format!("{repo_id}\0{reference}"));
    format!("{}{TRANSACTION_SUFFIX}", hex::encode(key))
}

pub(crate) fn lock_pending_ref(
    directory: &Path,
    name: &str,
    wait: bool,
) -> Result<Option<JournalLock>> {
    let key = name
        .strip_suffix(TRANSACTION_SUFFIX)
        .filter(|key| key.len() == 64 && key.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .context("invalid ref journal filename")?;
    // Reference hooks and drain workers share these stable sharded lock inodes.
    let lock = journal_open_options()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(directory.join(format!(".ref-lock-{}", &key[..2])))?;
    ensure!(lock.metadata()?.is_file(), "invalid ref journal lock file");
    if wait {
        FileExt::lock_exclusive(&lock)?;
    } else {
        match FileExt::try_lock_exclusive(&lock) {
            Ok(()) => (),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(None),
            Err(error) => return Err(error.into()),
        }
    }
    Ok(Some(JournalLock(lock)))
}

pub(crate) fn pending_record(path: &Path, filename: &str) -> Result<Option<PendingRef>> {
    let Some(record) = read_pending_record(path)? else {
        return Ok(None);
    };
    let push = &record.push;
    ensure!(
        !push.prepared
            && push.updates.len() == 1
            && push.updates[0].before != push.updates[0].after
            && !push.updates[0].name.starts_with(JOURNAL_REFS)
            && filename == pending_filename(push.repo_id, &push.updates[0].name),
        "invalid pending ref journal record"
    );
    if push.merge.is_some() {
        direct::validate_direct_record(&record)?;
    }
    Ok(Some(record))
}

fn read_pending_record(path: &Path) -> Result<Option<PendingRef>> {
    let file = match journal_open_options().read(true).open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open pending Git ref record"),
    };
    ensure!(file.metadata()?.is_file(), "invalid pending Git ref file");
    let record: PendingRef = serde_json::from_reader(BufReader::new(file))?;
    record.push.validate()?;
    Ok(Some(record))
}

fn valid_event_id(id: &str) -> bool {
    valid_ref_name(&format!("{JOURNAL_REFS}{id}"))
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
}

impl ReceivedPush {
    pub(crate) fn validate(&self) -> Result<()> {
        ensure!(
            self.repo_id > 0 && valid_event_id(&self.id),
            "invalid push journal identity"
        );
        ensure!(
            self.updates.iter().all(|update| {
                valid_ref_name(&update.name)
                    && valid_object_id(&update.before)
                    && valid_object_id(&update.after)
                    && update.before.len() == update.after.len()
            }) && (!self.prepared || self.updates.len() == 1)
                && self
                    .merge
                    .as_ref()
                    .is_none_or(|merge| merge.pr_id > 0 && self.updates.len() == 1)
                && self.initialization.as_ref().is_none_or(|init| {
                    !self.prepared && self.merge.is_none() && !init.previous_default.contains('\0')
                        && crate::file_tree::valid_file_path(&init.filename)
                        && crate::file_tree::file_path_within_limits(&init.filename)
                        && matches!(self.updates.as_slice(), [update]
                            if update.name.starts_with("refs/heads/") && zero_oid(&update.before)
                                && !zero_oid(&update.after) && update.verify_ref.is_empty() && update.verify_sha.is_empty())
                }),
            "invalid push journal updates"
        );
        Ok(())
    }
}

pub(crate) fn journal_open_options() -> fs::OpenOptions {
    let mut options = nofollow_options();
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    options
}

pub(crate) fn promote_pending_ref(directory: &Path, path: &Path, id: &str) -> Result<()> {
    let ready = directory.join(format!("{id}.json"));
    match fs::symlink_metadata(&ready) {
        Ok(_) => bail!("push journal entry already exists"),
        Err(error) if error.kind() == io::ErrorKind::NotFound => (),
        Err(error) => return Err(error.into()),
    }
    fs::rename(path, ready)?;
    File::open(directory)?.sync_all()?;
    Ok(())
}

fn inspect_ref(path: &Path, update: &ReceiveUpdate) -> Result<ExactRef> {
    let output = git(path)
        .args(exact_ref::query(&update.name)?)
        .output()
        .context("run git for-each-ref")?;
    ExactRef::checked(&output, &update.name, update.after.len())
}

fn read_ref(path: &Path, update: &ReceiveUpdate) -> Result<Option<String>> {
    match inspect_ref(path, update)? {
        ExactRef::Object(oid) => return Ok(Some(oid)),
        ExactRef::Symbolic => return Ok(None),
        ExactRef::Missing => {}
    }
    let run = |args: &[&str]| {
        git(path)
            .args(args)
            .output()
            .with_context(|| format!("run git {}", args[0]))
    };
    if symbolic_result(&run(&["symbolic-ref", "--quiet", &update.name])?)? {
        return Ok(None);
    }
    confirm_missing(&run(&["show-ref", "--verify", "--quiet", &update.name])?)?;
    Ok(Some("0".repeat(update.after.len())))
}

pub(crate) fn symbolic_result(output: &Output) -> Result<bool> {
    if output.status.success() {
        return Ok(true);
    }
    ensure!(
        output.status.code() == Some(1) && output.stderr.is_empty(),
        "could not inspect Git reference: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(false)
}

pub(crate) fn confirm_missing(output: &Output) -> Result<()> {
    // The quiet verification reports a missing exact ref with exit status 1
    // on Git 2.29. Repository errors can also make the hash lookup fail.
    ensure!(
        output.status.code() == Some(1) && output.stderr.is_empty(),
        "could not verify exact Git reference: {}",
        String::from_utf8_lossy(&output.stderr).trim()
    );
    Ok(())
}

pub(crate) fn zero_oid(oid: &str) -> bool {
    oid.bytes().all(|byte| byte == b'0')
}

pub(crate) fn new_event(
    repo_id: i64,
    pusher: &str,
    updates: Vec<ReceiveUpdate>,
) -> Result<ReceivedPush> {
    let at = Timestamp::now();
    let mut entropy = [0; 16];
    getrandom::fill(&mut entropy).map_err(|error| anyhow::anyhow!("journal entropy: {error}"))?;
    let id = format!(
        "{}-{}-r{repo_id}",
        at.strftime("%Y%m%dT%H%M%S%.9fZ"),
        hex::encode(entropy)
    );
    Ok(ReceivedPush {
        id,
        repo_id,
        pusher: pusher.to_owned(),
        at,
        updates,
        prepared: false,
        merge: None,
        initialization: None,
    })
}

/// Keep the lock on the renamed inode until the caller finishes publication.
pub(crate) struct JournalLock(pub(crate) File);

impl Drop for JournalLock {
    fn drop(&mut self) {
        let _ = FileExt::unlock(&self.0);
    }
}

pub(crate) fn persist_locked(
    directory: &Path,
    name: &str,
    record: &impl Serialize,
) -> Result<JournalLock> {
    stage_locked(directory, name, record)?.publish()
}

pub(crate) struct StagedRecord {
    temporary: tempfile::NamedTempFile,
    destination: PathBuf,
}

impl StagedRecord {
    pub(crate) fn publish(self) -> Result<JournalLock> {
        let directory = self
            .destination
            .parent()
            .context("missing Git journal directory")?;
        let file = JournalLock(self.temporary.persist(&self.destination)?);
        File::open(directory)?.sync_all()?;
        Ok(file)
    }
}

pub(crate) fn stage_locked(
    directory: &Path,
    name: &str,
    record: &impl Serialize,
) -> Result<StagedRecord> {
    let mut temporary = Builder::new()
        .prefix(PENDING_PREFIX)
        .tempfile_in(directory)?;
    FileExt::lock_exclusive(temporary.as_file())?;
    {
        let mut writer = BufWriter::new(&mut temporary);
        serde_json::to_writer(&mut writer, record)?;
        writer.write_all(b"\n")?;
        writer.flush()?;
    }
    temporary.as_file().sync_all()?;
    Ok(StagedRecord {
        temporary,
        destination: directory.join(name),
    })
}

#[cfg(test)]
mod tests {
    use super::{PendingRef, RecordedMerge, new_event};

    pub(super) fn git_output(path: &std::path::Path, args: &[&str]) -> anyhow::Result<String> {
        let output = crate::git(path).args(args).output()?;
        anyhow::ensure!(output.status.success(), "Git command failed: {args:?}");
        Ok(String::from_utf8(output.stdout)?.trim().to_owned())
    }

    #[test]
    fn pending_merge_preserves_raw_webhook_payload() -> anyhow::Result<()> {
        let payload = r#"{"title": "Review", "id": 3}"#;
        let mut push = new_event(1, "reviewer", Vec::new())?;
        push.merge = Some(RecordedMerge {
            pr_id: 3,
            auto: false,
            queue_entry: 0,
            payload: serde_json::value::RawValue::from_string(payload.to_owned())?,
        });
        let pending = PendingRef {
            receive_id: push.id.clone(),
            push,
        };
        let encoded = serde_json::to_vec(&pending)?;
        let decoded: PendingRef = serde_json::from_reader(encoded.as_slice())?;
        assert_eq!(decoded.receive_id, pending.receive_id);
        assert_eq!(decoded.push.merge.unwrap().payload.get(), payload);
        Ok(())
    }

    #[test]
    fn creation_only_journals_an_actual_change() -> anyhow::Result<()> {
        let repo = tempfile::tempdir()?;
        let journal = tempfile::tempdir()?;
        let run = |args: &[&str]| git_output(repo.path(), args);
        run(&["init", "--bare", "-q"])?;
        let oid = run(&["mktree"])?;
        let name = "refs/tags/release";
        let absent = "0".repeat(oid.len());
        let pending = journal.path().join(super::pending_filename(1, name));
        let record = |phase, before: &str, after: &str| {
            super::record_ref_transaction(
                journal.path(),
                repo.path(),
                phase,
                "push",
                1,
                "owner",
                format!("{before} {after} {name}\n").as_bytes(),
            )
        };
        use super::Phase::{Committed, Prepared};
        record(Prepared, &absent, &oid)?;
        assert!(pending.exists());
        run(&["update-ref", name, &oid])?;
        record(Committed, &absent, &oid)?;
        assert!(!pending.exists());
        run(&["pack-refs", "--all"])?;
        record(Prepared, &absent, &oid)?;
        assert!(!pending.exists());
        record(Prepared, &oid, &absent)?;
        assert!(pending.exists());
        run(&["update-ref", "-d", name])?;
        record(Committed, &oid, &absent)?;
        assert!(!pending.exists());
        Ok(())
    }

    #[test]
    fn staging_never_exposes_an_unpublished_record() -> anyhow::Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        let name = "merge.ref";
        let path = dir.join(name);
        let staged = super::stage_locked(dir, name, &42)?;
        assert!(!path.exists());
        assert!(
            staged
                .temporary
                .path()
                .file_name()
                .unwrap()
                .to_str()
                .unwrap()
                .starts_with(super::PENDING_PREFIX)
        );
        drop(staged);
        assert_eq!(dir.read_dir()?.count(), 0);
        let staged = super::stage_locked(dir, name, &43)?;
        let inherited = staged.temporary.as_file().try_clone()?;
        let published = staged.publish()?;
        assert_eq!(std::fs::read_to_string(&path)?, "43\n");
        let reader = std::fs::File::open(path)?;
        assert_eq!(
            fs2::FileExt::try_lock_exclusive(&reader)
                .unwrap_err()
                .kind(),
            std::io::ErrorKind::WouldBlock
        );
        drop(published);
        fs2::FileExt::try_lock_exclusive(&reader)?;
        drop(inherited);
        Ok(())
    }
}
