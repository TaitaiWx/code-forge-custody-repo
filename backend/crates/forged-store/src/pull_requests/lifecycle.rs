use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::{
    AccountCredential, Identity, PendingPushWorkflow, ReadableRepository, Store,
    catalog::now,
    discussion_notifications::{CommentDiscussion, discussion_path, notify_comment_mentions},
    lfs_write::{UploadTransaction, storage_query},
    pull_request_reviews::codeowners::request_reviews,
    push_ci::{
        QueuePipeline, ensure_dispatch_workspace, pipeline_branch_reference, record_workflow_plan,
    },
    webhooks::enqueue_webhooks_in_transaction,
};

use super::{PullRequest, PullRequestComment, PullRequestError, lock_pull_request};

pub struct NewPullRequest<'a> {
    pub title: &'a str,
    pub description: &'a str,
    pub source_branch: &'a str,
    pub target_branch: &'a str,
    pub is_draft: bool,
}

pub struct PullRequestWorkflows<'a> {
    pub head: &'a str,
    pub workflows: &'a [PendingPushWorkflow],
}

#[derive(Clone, Copy)]
pub enum PullRequestChange {
    Close,
    Reopen,
    SetDraft(bool),
}

impl Store {
    pub async fn create_pull_request(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        new: NewPullRequest<'_>,
        dispatch: Option<PullRequestWorkflows<'_>>,
        codeowners: &[String],
    ) -> Result<PullRequest, PullRequestError> {
        let (mut tx, writer) = self
            .begin_pull_request_change(repo, actor, credential)
            .await?;
        if writer != dispatch.is_some() {
            // A change of role invalidates the caller's CI planning decision.
            return Err(PullRequestError::Changed);
        }
        let number = next_pull_request_number(&mut tx, repo.id).await?;
        let at = now();
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO pull_requests (repo_id, number, title, description,
            source_branch, target_branch, state, author_id, created_at, updated_at, is_draft)
            VALUES ($1, $2, $3, $4, $5, $6, 'open', $7, $8, $8, $9)"
            )
            .bind(repo.id)
            .bind(number)
            .bind(new.title)
            .bind(new.description)
            .bind(new.source_branch)
            .bind(new.target_branch)
            .bind(actor.id)
            .bind(&at)
            .bind(i64::from(new.is_draft)),
            execute
        )?;
        let pr = lock_pull_request(&mut tx, repo.id, number).await?;
        request_reviews(&mut tx, repo, &pr, codeowners, &at).await?;
        emit_lifecycle(&mut tx, repo, &pr, actor, "pr.opened", &at).await?;
        notify_watchers(&mut tx, repo, &pr, actor, &at).await?;
        if let Some(dispatch) = dispatch {
            enqueue_lifecycle_workflows(&mut tx, &pr, &at, dispatch).await?;
        }
        tx.commit().await.context("commit pull request creation")?;
        Ok(pr)
    }

    pub async fn change_pull_request(
        &self,
        repo: &ReadableRepository,
        observed: &PullRequest,
        actor: &Identity,
        credential: AccountCredential<'_>,
        change: PullRequestChange,
        dispatch: Option<PullRequestWorkflows<'_>>,
    ) -> Result<PullRequest, PullRequestError> {
        let (mut tx, writer) = self
            .begin_pull_request_change(repo, actor, credential)
            .await?;
        let pr = lock_pull_request(&mut tx, repo.id, observed.number).await?;
        if pr.id != observed.id
            || pr.state != observed.state
            || pr.source_branch != observed.source_branch
            || pr.target_branch != observed.target_branch
            || pr.source_repo_id != observed.source_repo_id
        {
            return Err(PullRequestError::Changed);
        }
        if !writer && actor.id != pr.author_id {
            return Err(PullRequestError::Forbidden);
        }
        let at = now();
        match change {
            PullRequestChange::Close if pr.state == "open" => {
                storage_query!(
                    &mut tx,
                    sqlx::query(
                        "UPDATE pull_requests SET state = 'closed',
                    merge_commit = '', closed_at = $2, updated_at = $2 WHERE id = $1"
                    )
                    .bind(pr.id)
                    .bind(&at),
                    execute
                )?;
                emit_lifecycle(&mut tx, repo, &pr, actor, "pr.closed", &at).await?;
            }
            PullRequestChange::Reopen if pr.state == "closed" => {
                let same_repository =
                    pr.source_repo_id.is_none() && !pr.source_branch.starts_with("refs/forks/");
                if (writer && same_repository) != dispatch.is_some() {
                    return Err(PullRequestError::Changed);
                }
                storage_query!(
                    &mut tx,
                    sqlx::query(
                        "UPDATE pull_requests SET state = 'open',
                    merge_commit = '', closed_at = NULL, updated_at = $2 WHERE id = $1"
                    )
                    .bind(pr.id)
                    .bind(&at),
                    execute
                )?;
                if let Some(dispatch) = dispatch {
                    enqueue_lifecycle_workflows(&mut tx, &pr, &at, dispatch).await?;
                }
            }
            PullRequestChange::Reopen if pr.state == "open" => return Ok(pr),
            PullRequestChange::SetDraft(draft) if pr.state == "open" => {
                storage_query!(
                    &mut tx,
                    sqlx::query(
                        "UPDATE pull_requests SET is_draft = $2,
                    updated_at = $3 WHERE id = $1"
                    )
                    .bind(pr.id)
                    .bind(i64::from(draft))
                    .bind(&at),
                    execute
                )?;
            }
            _ => return Err(PullRequestError::InvalidState),
        }
        let updated = lock_pull_request(&mut tx, repo.id, observed.number).await?;
        tx.commit().await.context("commit pull request state")?;
        Ok(updated)
    }

    pub async fn add_pull_request_comment(
        &self,
        repo: &ReadableRepository,
        number: i64,
        actor: &Identity,
        credential: AccountCredential<'_>,
        body: &str,
        mentions: &[String],
    ) -> Result<(PullRequestComment, Vec<i64>), PullRequestError> {
        let (mut tx, _) = self
            .begin_pull_request_change(repo, actor, credential)
            .await?;
        let pr = lock_pull_request(&mut tx, repo.id, number).await?;
        let created_at = now();
        let id: i64 = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO pr_comments
            (pr_id, author_id, body, created_at) VALUES ($1, $2, $3, $4) RETURNING id"
            )
            .bind(pr.id)
            .bind(actor.id)
            .bind(body)
            .bind(&created_at),
            fetch_one
        )?;
        storage_query!(
            &mut tx,
            sqlx::query("UPDATE pull_requests SET updated_at = $2 WHERE id = $1")
                .bind(pr.id)
                .bind(&created_at),
            execute
        )?;
        let notification_ids = notify_comment_mentions(
            &mut tx,
            repo,
            actor,
            CommentDiscussion::PullRequest(number),
            body,
            mentions,
            &created_at,
        )
        .await?;
        tx.commit().await.context("commit pull request comment")?;
        Ok((
            PullRequestComment {
                id,
                author: actor.username.clone(),
                body: body.into(),
                created_at,
            },
            notification_ids,
        ))
    }
}

pub(crate) async fn next_pull_request_number(
    tx: &mut UploadTransaction,
    repo_id: i64,
) -> Result<i64> {
    storage_query!(
        &mut *tx,
        sqlx::query(
            "INSERT INTO repo_counters (repo_id) VALUES ($1)
            ON CONFLICT(repo_id) DO NOTHING"
        )
        .bind(repo_id),
        execute
    )?;
    Ok(storage_query!(
        tx,
        sqlx::query_scalar(
            "UPDATE repo_counters SET next_pr = next_pr + 1
            WHERE repo_id = $1 RETURNING next_pr - 1"
        )
        .bind(repo_id),
        fetch_one
    )?)
}

pub(crate) async fn emit_lifecycle(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    pr: &PullRequest,
    actor: &Identity,
    kind: &str,
    at: &str,
) -> Result<()> {
    let payload = serde_json::json!({"pr": pr, "repo": {"id": repo.id, "owner": repo.namespace, "name": repo.name}});
    enqueue_webhooks_in_transaction(tx, repo.id, kind, &payload).await?;
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at)
        VALUES ($1, $2, $3, $4, $5)"
        )
        .bind(repo.id)
        .bind(actor.id)
        .bind(kind)
        .bind(payload.to_string())
        .bind(at),
        execute
    )?;
    Ok(())
}

pub(crate) async fn notify_watchers(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    pr: &PullRequest,
    actor: &Identity,
    at: &str,
) -> Result<()> {
    let summary = format!("{} opened PR #{}: {}", actor.username, pr.number, pr.title);
    let url = discussion_path(repo, "prs", pr.number);
    // A retained watch must not expose a private title to a former member.
    storage_query!(tx, sqlx::query("INSERT INTO notifications (user_id, repo_id, kind, summary, url, created_at)
        SELECT w.user_id, r.id, 'pr.opened', $3, $4, $5 FROM watches w JOIN repos r ON r.id = w.repo_id
        JOIN users u ON u.id = w.user_id WHERE r.id = $1 AND u.id <> $2 AND u.id > 0
          AND u.deleted_at = '' AND u.retired_at = '' AND (r.is_private = 0 OR u.is_admin <> 0
            OR (r.org_id IS NULL AND r.owner_id = u.id)
            OR EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = r.org_id AND m.user_id = u.id AND m.role <> '')
            OR EXISTS (SELECT 1 FROM repo_collaborators c WHERE c.repo_id = r.id AND c.user_id = u.id))")
        .bind(repo.id).bind(actor.id).bind(summary).bind(url).bind(at), execute)?;
    Ok(())
}

async fn enqueue_lifecycle_workflows(
    tx: &mut UploadTransaction,
    pr: &PullRequest,
    at: &str,
    dispatch: PullRequestWorkflows<'_>,
) -> Result<()> {
    if dispatch.workflows.is_empty() {
        return Ok(());
    }
    ensure_dispatch_workspace(tx, pr.repo_id).await?;
    let reference = pipeline_branch_reference(&pr.source_branch);
    for workflow in dispatch.workflows {
        let event = format!(
            "pr\0{}\0{}\0{}\0{}",
            pr.id, at, dispatch.head, workflow.path
        );
        let key = hex::encode(Sha256::digest(event));
        record_workflow_plan(
            tx,
            QueuePipeline {
                repo_id: pr.repo_id,
                commit: dispatch.head,
                reference: &reference,
                path: &workflow.path,
                trigger: "pull_request",
                timestamp: at,
                event_key: Some(&key),
                workflow_sha: "",
            },
            &workflow.plan,
        )
        .await?;
    }
    Ok(())
}
