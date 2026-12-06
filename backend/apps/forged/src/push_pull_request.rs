use anyhow::Result;
use forged_git::{ReadRepository, ReceiveUpdate, ReceivedPush, valid_stored_branch_name};
use forged_store::Store;

use crate::push_ci::{PullRequestSync, queue_pr_synchronize};

pub(crate) async fn queue_synchronizations(
    store: &Store,
    repo: &ReadRepository,
    event: &ReceivedPush,
    update: &ReceiveUpdate,
) -> Result<()> {
    let Some(branch) = update.name.strip_prefix("refs/heads/") else {
        return Ok(());
    };
    for target in store
        .open_pr_targets_for_push(event.repo_id, branch, event.at)
        .await?
    {
        if !valid_stored_branch_name(&target) {
            continue;
        }
        let Some(target_tip) = repo.resolve_stored_branch_commit(&target).await? else {
            continue;
        };
        queue_pr_synchronize(
            store,
            repo,
            PullRequestSync {
                repo_id: event.repo_id,
                event_id: &event.id,
                reference: &update.name,
                head: &update.after,
                target: &target,
                target_tip: &target_tip,
            },
        )
        .await?;
    }
    Ok(())
}
