use super::{
    PENDING_PREFIX, PendingRef, Phase, ReceiveUpdate, ReceivedPush, check_destination,
    lock_pending_ref, parse_updates, pending_filename, pending_record, persist_locked,
    promote_pending_ref, read_pending_record, read_ref, valid_event_id, valid_object_id,
    valid_ref_name, zero_oid,
};
use anyhow::{Context, Result, ensure};
use std::fs::{self, File};
use std::io::{self, BufRead};
use std::path::Path;

pub(crate) fn persist_direct_intent(directory: &Path, event: &ReceivedPush) -> Result<File> {
    check_destination(directory, event.repo_id)?;
    let mut push = event.clone();
    push.prepared = false;
    let record = PendingRef {
        push,
        receive_id: event.id.clone(),
    };
    validate_direct_record(&record)?;
    let name = direct_intent_name(&event.id)?;
    persist_locked(directory, &name, &record)
}

pub(crate) fn remove_direct_intent(directory: &Path, event_id: &str) -> Result<()> {
    remove_record(directory, &directory.join(direct_intent_name(event_id)?))
}

pub fn record_direct_ref_transaction(
    directory: &Path,
    repo_path: &Path,
    phase: Phase,
    event_id: &str,
    repo_id: i64,
    pusher: &str,
    input: impl BufRead,
) -> Result<()> {
    check_destination(directory, repo_id)?;
    let intent = directory.join(direct_intent_name(event_id)?);
    let record = read_pending_record(&intent)?.context("missing direct Git publication intent")?;
    let target = validate_direct_record(&record)?;
    ensure!(
        record.push.id == event_id
            && record.push.repo_id == repo_id
            && record.push.pusher == pusher,
        "direct Git publication identity mismatch"
    );
    require_target(input, target)?;

    let filename = pending_filename(repo_id, &target.name);
    let _lock = lock_pending_ref(directory, &filename, true)?;
    let path = directory.join(&filename);
    let previous = pending_record(&path, &filename)?;
    if phase == Phase::Prepared {
        let current = read_ref(repo_path, target)?;
        ensure!(
            current.as_deref() == Some(target.before.as_str()),
            "direct Git publication did not lock the expected target"
        );
        if let Some(previous) = previous {
            if previous.push.id == event_id {
                ensure!(
                    previous.push.updates[0] == *target,
                    "direct Git publication update mismatch"
                );
                return Ok(());
            }
            reconcile_predecessor(directory, &path, &previous, current.as_deref())?;
        }
        // The publisher locks this inode. Preserve its lock as the record moves
        // through the per-ref slot and on to the journal workers.
        fs::hard_link(&intent, &path)?;
        File::open(directory)?.sync_all()?;
    } else if let Some(previous) = previous.filter(|previous| previous.push.id == event_id) {
        ensure!(
            previous.push.updates[0] == *target,
            "direct Git publication update mismatch"
        );
        let committed = phase == Phase::Committed
            || read_ref(repo_path, target)?.as_deref() == Some(target.after.as_str());
        if committed {
            promote_pending_ref(directory, &path, event_id)?;
        } else {
            remove_record(directory, &path)?;
        }
    }
    Ok(())
}

/// Check after Git has exited while the caller still holds the intent inode.
pub(crate) fn confirm_direct_publication(
    directory: &Path,
    repo_path: &Path,
    event: &ReceivedPush,
) -> Result<bool> {
    event.validate()?;
    let [target] = event.updates.as_slice() else {
        return Ok(false);
    };
    let filename = pending_filename(event.repo_id, &target.name);
    let Some(_lock) = lock_pending_ref(directory, &filename, false)? else {
        return Ok(false);
    };

    if let Some(ready) = read_pending_record(&directory.join(format!("{}.json", event.id)))? {
        let update = validate_direct_record(&ready)?;
        ensure!(
            ready.push.id == event.id && ready.push.repo_id == event.repo_id && update == target,
            "ready Git publication record mismatch"
        );
        return Ok(true);
    }

    let path = directory.join(&filename);
    if let Some(pending) = pending_record(&path, &filename)?
        && pending.push.id == event.id
        && validate_direct_record(&pending)? == target
        && read_ref(repo_path, target)?.as_deref() == Some(target.after.as_str())
    {
        promote_pending_ref(directory, &path, &event.id)?;
        return Ok(true);
    }
    Ok(false)
}

pub(super) fn validate_direct_record(record: &PendingRef) -> Result<&ReceiveUpdate> {
    let push = &record.push;
    push.validate()?;
    let [target] = push.updates.as_slice() else {
        anyhow::bail!("direct Git publication needs one target");
    };
    let initialization = push.initialization.is_some();
    ensure!(
        !push.prepared
            && !push.pusher.is_empty()
            && record.receive_id == push.id
            && target.name.starts_with("refs/heads/")
            && target.before != target.after
            && !zero_oid(&target.after)
            && (initialization
                || (push.merge.is_some()
                    && !zero_oid(&target.before)
                    && target.verify_ref != target.name
                    && (target.verify_ref.starts_with("refs/heads/")
                        || target.verify_ref.starts_with("refs/forks/"))
                    && valid_ref_name(&target.verify_ref)
                    && valid_object_id(&target.verify_sha)
                    && target.verify_sha.len() == target.after.len()
                    && !zero_oid(&target.verify_sha))),
        "invalid direct Git publication record"
    );
    Ok(target)
}

fn require_target(input: impl BufRead, target: &ReceiveUpdate) -> Result<()> {
    // Git includes verify-only refs in the hook input, sometimes with an
    // all-zero new OID. Only the intended changed target supplies evidence.
    let updates = parse_updates(input, true)?;
    let mut matching = updates.iter().filter(|update| {
        update.name == target.name && update.before == target.before && update.after == target.after
    });
    ensure!(
        matching.next().is_some() && matching.next().is_none(),
        "direct Git publication target missing from reference transaction"
    );
    Ok(())
}

fn direct_intent_name(event_id: &str) -> Result<String> {
    ensure!(
        valid_event_id(event_id),
        "invalid direct Git publication ID"
    );
    Ok(format!("{PENDING_PREFIX}direct-{event_id}"))
}

fn reconcile_predecessor(
    directory: &Path,
    path: &Path,
    previous: &PendingRef,
    current: Option<&str>,
) -> Result<()> {
    if current == Some(previous.push.updates[0].after.as_str()) {
        promote_pending_ref(directory, path, &previous.push.id)
    } else {
        remove_record(directory, path)
    }
}

fn remove_record(directory: &Path, path: &Path) -> Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(File::open(directory)?.sync_all()?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
    }
}
