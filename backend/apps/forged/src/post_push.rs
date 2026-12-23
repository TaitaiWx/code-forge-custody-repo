use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use anyhow::{Context, Result};
use forged_git::{ReceivedPush, drain_push_journal};
use forged_store::{InitialBranchEffect, PushRefEffect, RecordedMergeEffect, Store};
use jiff::Timestamp;
use tokio_util::sync::CancellationToken;

use crate::{
    git_access::LOCK_TIMEOUT,
    push_ci, repository_index,
    repository_storage::{self, IntegrityQueue},
};

pub(crate) fn start(
    workers: &mut tokio::task::JoinSet<()>,
    root: PathBuf,
    store: Store,
    push_mirrors: bool,
    shutdown: CancellationToken,
) {
    let (fsck, queue) = IntegrityQueue::channel(64);
    let fsck = Arc::new(fsck);
    workers.spawn({
        let (root, store, fsck, shutdown) =
            (root.clone(), store.clone(), fsck.clone(), shutdown.clone());
        async move { drain(&root, &store, &fsck, push_mirrors, &shutdown).await }
    });
    workers.spawn(async move {
        repository_storage::run_integrity_checks(&store, &root, &fsck, queue, &shutdown).await
    });
}

async fn drain(
    root: &Path,
    store: &Store,
    fsck: &IntegrityQueue,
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
        let succeeded = result.is_ok();
        let delay = match result {
            Ok(()) => Duration::from_secs(1),
            Err(error) => {
                eprintln!("Git push journal: {error:#}");
                Duration::from_secs(3)
            }
        };
        tokio::select! {
            _ = shutdown.cancelled() => break,
            _ = forged_git::wait_for_push(), if succeeded => (),
            _ = tokio::time::sleep(delay) => (),
        }
    }
}

async fn apply(
    store: &Store,
    root: &Path,
    fsck: &IntegrityQueue,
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
    let (opened, actor_id) = tokio::try_join!(
        repository_storage::open_repository(store, root, event.repo_id),
        store.push_effect_actor(&event.pusher)
    )?;
    let Some((mut repo, git)) = opened else {
        return Ok(());
    };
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
    let mut check_integrity = false;
    let mut default_tip = None;
    for batch in event.updates.chunks(32) {
        let effects = batch
            .iter()
            .map(|update| PushRefEffect {
                event_id: &event.id,
                pusher: &event.pusher,
                at: event.at,
                reference: &update.name,
                before: &update.before,
                after: &update.after,
            })
            .collect::<Vec<_>>();
        let live = batch
            .iter()
            .filter(|update| {
                update.before != update.after && !update.after.bytes().all(|byte| byte == b'0')
            })
            .collect::<Vec<_>>();
        let merge = event.merge.as_ref().map(|merge| RecordedMergeEffect {
            pr_id: merge.pr_id,
            auto: merge.auto,
            queue_entry: merge.queue_entry,
            payload: &merge.payload,
        });
        let persist = store.persist_push_ref_effects(&repo, actor_id, &effects, merge);
        if live.is_empty() {
            persist.await?;
            continue;
        }
        check_integrity = true;
        for update in &live {
            if update.name.strip_prefix("refs/heads/") == Some(repo.default_branch.as_str()) {
                default_tip = initialized_tip.as_deref().or(Some(update.after.as_str()));
            }
        }
        if repo.is_archived {
            persist.await?;
        } else {
            let (recorded, prepared) =
                tokio::join!(persist, push_ci::prepare_pushes(store, &git, &event, live));
            recorded?;
            prepared?.publish(store, &git, actor_id).await?;
        }
    }
    if let Some(tip) = default_tip {
        repository_index::refresh(store, &repo, &git, tip).await?;
    }
    if check_integrity {
        drop(git);
        fsck.send(repo.id).await?;
    }
    Ok(())
}
