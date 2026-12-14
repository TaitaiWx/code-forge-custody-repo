use std::{
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::{Context, Result};
use forged_git::{ReceivedPush, drain_push_journal};
use forged_store::{InitialBranchEffect, PushRefEffect, RecordedMergeEffect, Store};
use jiff::Timestamp;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    git_access::LOCK_TIMEOUT, push_ci, push_pull_request, repository_index, repository_storage,
};

pub(crate) async fn run(
    root: PathBuf,
    store: Store,
    push_mirrors: bool,
    shutdown: CancellationToken,
) {
    let (fsck, queue) = mpsc::channel(64);
    tokio::join!(
        drain(&root, &store, &fsck, push_mirrors, &shutdown),
        repository_storage::run_integrity_checks(&store, &root, queue, &shutdown),
    );
}

async fn drain(
    root: &Path,
    store: &Store,
    fsck: &mpsc::Sender<i64>,
    push_mirrors: bool,
    shutdown: &CancellationToken,
) {
    let directory = root.join(".forged-push-outbox");
    loop {
        let pass = drain_push_journal(
            &directory,
            |id| async move {
                Ok(repository_storage::open_repository(store, root, id)
                    .await?
                    .map(|(_, git)| git))
            },
            |event| async move {
                tokio::time::timeout(
                    Duration::from_secs(120),
                    apply(store, root, fsck, push_mirrors, event),
                )
                .await
                .context("push effects timed out")?
            },
        );
        let result = tokio::select! {
            _ = shutdown.cancelled() => break,
            result = pass => result,
        };
        let delay = match result {
            Ok(()) => Duration::from_secs(1),
            Err(error) => {
                eprintln!("Git push journal: {error:#}");
                Duration::from_secs(3)
            }
        };
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = tokio::time::sleep(delay) => (),
        }
    }
}

async fn apply(
    store: &Store,
    root: &Path,
    fsck: &mpsc::Sender<i64>,
    push_mirrors: bool,
    event: ReceivedPush,
) -> Result<()> {
    // Take the queue lock before opening a repository whose initial HEAD and
    // database default may still be settling in the original request.
    let initialization_lock = if event.initialization.is_some() {
        Some(forged_git::lock_repository_merge_queue(root, event.repo_id, LOCK_TIMEOUT).await?)
    } else {
        None
    };
    let Some((mut repo, git)) =
        repository_storage::open_repository(store, root, event.repo_id).await?
    else {
        return Ok(());
    };
    let actor_id = store.push_effect_actor(&event.pusher).await?;
    let initialized_tip = if let Some(initialization) = &event.initialization {
        let update = event
            .updates
            .first()
            .context("initialization journal entry has no reference update")?;
        let branch = update
            .name
            .strip_prefix("refs/heads/")
            .context("initialization journal entry is missing its branch")?;
        let tip = git.resolve_stored_branch_commit(branch).await?;
        let _approval = if let Some(root_org) = store.push_approval_root(repo.id).await? {
            Some(forged_git::lock_repository_approval_policy(root, root_org, LOCK_TIMEOUT).await?)
        } else {
            None
        };
        let effect = InitialBranchEffect {
            event: &event.id,
            repo: repo.id,
            previous_default: &initialization.previous_default,
            branch,
            sha: &update.after,
            filename: &initialization.filename,
            actor: actor_id,
            at: event.at,
        };
        if let Some((reservation, apply_default)) = store
            .reserve_initialization_recovery(&effect, tip.is_some())
            .await?
        {
            reservation
                .finish_initialization(effect, apply_default)
                .await?;
            if apply_default {
                repo.default_branch = branch.to_owned();
            }
        }
        let tip = tip.filter(|_| repo.default_branch == branch);
        if tip.is_some() {
            git.advertise_initialized_branch(branch).await?;
        }
        tip
    } else {
        None
    };
    drop(initialization_lock);
    if push_mirrors
        && event.updates.iter().any(|update| {
            update.before != update.after
                && (update.name.starts_with("refs/heads/") || update.name.starts_with("refs/tags/"))
        })
    {
        store
            .schedule_push_mirrors(repo.id, &event.id, Timestamp::now())
            .await?;
    }
    if let Some(merge) = event.merge.as_ref() {
        let commit = &event
            .updates
            .first()
            .context("merge journal entry has no reference update")?
            .after;
        store
            .persist_recorded_merge_effects(
                &repo,
                RecordedMergeEffect {
                    event_id: &event.id,
                    pr_id: merge.pr_id,
                    commit,
                    at: event.at,
                    auto: merge.auto,
                    pusher: &event.pusher,
                    queue_entry: merge.queue_entry,
                    payload: &merge.payload,
                },
            )
            .await?;
    }

    let mut check_integrity = false;
    let mut default_tip = None;
    for update in event
        .updates
        .iter()
        .filter(|update| update.before != update.after)
    {
        store
            .persist_push_ref_effects(
                &repo,
                actor_id,
                PushRefEffect {
                    event_id: &event.id,
                    pusher: &event.pusher,
                    at: event.at,
                    reference: &update.name,
                    before: &update.before,
                    after: &update.after,
                },
            )
            .await?;

        let branch = update.name.strip_prefix("refs/heads/");
        if update.after.bytes().all(|byte| byte == b'0') {
            continue;
        }
        check_integrity = true;
        if branch == Some(repo.default_branch.as_str()) {
            default_tip = initialized_tip.as_deref().or(Some(update.after.as_str()));
        }
        if !repo.is_archived {
            push_ci::queue_push(store, &git, repo.id, &event.id, update).await?;
            push_pull_request::queue_synchronizations(store, &git, &event, update).await?;
        }
    }
    if let Some(tip) = default_tip {
        repository_index::refresh(store, &repo, &git, tip).await?;
    }
    if check_integrity {
        drop(git);
        fsck.send(repo.id)
            .await
            .context("queue Git integrity check")?;
    }
    Ok(())
}
