use super::{
    PendingRef, ReceiveUpdate, ReceivedPush, StagedRecord, check_destination, lock_pending_ref,
    pending_filename, pending_record, promote_pending_ref, read_pending_record, read_ref,
    stage_locked, valid_object_id, valid_ref_name, zero_oid,
};
use anyhow::{Context, Result, ensure};
use std::path::Path;

pub(crate) fn stage_direct_intent(
    directory: &Path,
    event: ReceivedPush,
) -> Result<(ReceivedPush, StagedRecord)> {
    check_destination(directory, event.repo_id)?;
    let record = PendingRef {
        receive_id: event.id.clone(),
        push: event,
    };
    validate_direct_record(&record)?;
    let name = pending_filename(record.push.repo_id, &record.push.updates[0].name);
    let intent = stage_locked(directory, &name, &record)?;
    Ok((record.push, intent))
}

impl StagedRecord {
    pub(crate) fn publish_direct(
        self,
        repository: &Path,
        event: &ReceivedPush,
    ) -> Result<super::JournalLock> {
        let target = &event.updates[0];
        let directory = self
            .destination
            .parent()
            .context("missing journal directory")?;
        let filename = pending_filename(event.repo_id, &target.name);
        ensure!(
            self.destination == directory.join(&filename),
            "journal target mismatch"
        );
        let _lock = lock_pending_ref(directory, &filename, true)?;
        if event.initialization.is_some() {
            ensure!(
                read_ref(repository, target)?.as_deref() == Some(target.before.as_str()),
                "initial branch already exists"
            );
        }
        if let Some(previous) = pending_record(&self.destination, &filename)?
            && previous.push.updates[0].after == target.before
        {
            promote_pending_ref(directory, &self.destination, &previous.push.id)?;
        }
        self.publish()
    }
}

pub(crate) fn confirm_direct_publication(
    directory: &Path,
    repo_path: &Path,
    event: &ReceivedPush,
    committed: bool,
) -> Result<bool> {
    event.validate()?;
    let [target] = event.updates.as_slice() else {
        return Ok(false);
    };
    let filename = pending_filename(event.repo_id, &target.name);
    let Some(_lock) = lock_pending_ref(directory, &filename, false)? else {
        return Ok(false);
    };

    if !committed
        && let Some(ready) = read_pending_record(&directory.join(format!("{}.json", event.id)))?
    {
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
        && (committed || read_ref(repo_path, target)?.as_deref() == Some(target.after.as_str()))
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

#[tokio::test]
async fn preparation_rechecks_both_locked_branches_and_rejects_symbolic_refs() -> Result<()> {
    use crate::{RepositoryLayout, lock_repository_for_read, provision_repository};
    crate::check_receive_git()?;
    let root = tempfile::tempdir()?;
    provision_repository(
        root.path().to_owned(),
        "team".into(),
        "review".into(),
        1,
        RepositoryLayout::Id,
    )
    .await
    .expect("provision repository")
    .complete(true)
    .await?;
    let lock = lock_repository_for_read(root.path(), 1, std::time::Duration::from_secs(5)).await?;
    let repo = lock
        .open("team", "review")
        .await?
        .context("missing repository")?;
    let journal = root.path().join(".forged-push-outbox");
    std::fs::create_dir_all(&journal)?;
    let run = |args: &[&str]| super::tests::git_output(repo.as_ref(), args);
    let tree = run(&["mktree"])?;
    let commit = |message: &str, parent: Option<&str>| {
        let mut args = vec![
            "-c",
            "user.name=Author",
            "-c",
            "user.email=author@example.test",
            "commit-tree",
            &tree,
            "-m",
            message,
        ];
        if let Some(oid) = parent {
            args.extend(["-p", oid]);
        }
        run(&args)
    };
    let before = commit("Base", None)?;
    let after = commit("Change", Some(&before))?;
    let target = "refs/heads/release";
    run(&["update-ref", "refs/heads/main", &before])?;
    run(&["update-ref", "refs/heads/topic", &after])?;
    run(&["symbolic-ref", target, "refs/heads/main"])?;
    let start = async || {
        repo.prepare_publication(
            crate::PullRequestPublication {
                pr_id: 1,
                pusher: "owner",
                target: "release",
                source: "topic",
                before: &before,
                head: &after,
                result: &after,
                auto: false,
                payload: serde_json::value::to_raw_value(&())?,
            },
            None,
            None,
        )
        .await?
        .start()
        .await
    };
    let prepare = async || start().await?.lock().await;
    let assert_changed = async || {
        assert!(matches!(
            prepare()
                .await
                .err()
                .and_then(|e| e.downcast::<crate::PublicationError>().ok()),
            Some(crate::PublicationError::RefChanged)
        ));
    };
    let path = journal.join(pending_filename(1, target));
    assert_changed().await;
    assert!(!path.exists());
    run(&["update-ref", "--no-deref", target, &before])?;
    run(&["update-ref", "refs/heads/other", &after])?;
    run(&["symbolic-ref", "refs/heads/topic", "refs/heads/other"])?;
    assert_changed().await;
    run(&["update-ref", "--no-deref", "refs/heads/topic", &before])?;
    assert_changed().await;
    assert!(!path.exists());
    run(&["update-ref", "refs/heads/topic", &after])?;
    let started = start().await?;
    run(&["update-ref", "refs/heads/topic", &before, &after])?;
    assert!(matches!(
        started
            .lock()
            .await
            .err()
            .and_then(|e| e.downcast::<crate::PublicationError>().ok()),
        Some(crate::PublicationError::RefChanged)
    ));
    run(&["update-ref", "refs/heads/topic", &after, &before])?;
    let ready = prepare().await?;
    assert!(!path.exists());
    drop(ready);
    let wait = async {
        while repo.as_ref().join("refs/heads/release.lock").exists() {
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), wait).await?;
    assert_eq!(run(&["rev-parse", target])?, before);
    assert!(repo.merged_pull_tips(1).await?.is_none());
    let event = prepare().await?.publish().await?;
    assert_eq!(run(&["rev-parse", target])?, after);
    assert_eq!(
        repo.merged_pull_tips(1).await?,
        Some([before.clone(), after.clone()])
    );
    assert!(!path.exists());
    assert!(confirm_direct_publication(
        &journal,
        repo.as_ref(),
        &event,
        false
    )?);
    Ok(())
}
