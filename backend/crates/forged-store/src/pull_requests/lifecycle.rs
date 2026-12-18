use anyhow::{Context, Result};
use sha2::{Digest, Sha256};

use crate::{
    AccountCredential, Identity, PendingPushWorkflow, ReadableRepository, Store,
    catalog::now,
    discussion_notifications::{CommentDiscussion, discussion_path, notify_comment},
    lfs_write::{UploadTransaction, storage_query},
    pull_request_reviews::codeowners::request_reviews,
    push_ci::{
        QueuePipeline, ensure_dispatch_workspace, pipeline_branch_reference, record_workflow_plan,
    },
    webhooks::{ACTIVE_SUBSCRIPTIONS, enqueue_subscriptions, enqueue_webhooks_in_transaction},
};

use super::{DiscussionLock, PullRequest, PullRequestComment, PullRequestError, lock_pull_request};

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

pub struct PullRequestCreation<'a> {
    store: &'a Store,
    tx: UploadTransaction,
}

#[must_use]
pub struct AllocatedPullRequest<'store, 'input> {
    pending: PendingPullRequest<'store>,
    repo: &'input ReadableRepository,
    actor: &'input Identity,
    dispatch: Option<PullRequestWorkflows<'input>>,
    codeowners: &'input [String],
}

#[must_use]
pub struct PendingPullRequest<'a> {
    store: &'a Store,
    tx: UploadTransaction,
    pr: PullRequest,
    dispatch: bool,
}

impl<'a> PullRequestCreation<'a> {
    pub async fn allocate<'input>(
        self,
        repo: &'input ReadableRepository,
        actor: &'input Identity,
        credential: AccountCredential<'_>,
        new: NewPullRequest<'_>,
        dispatch: Option<PullRequestWorkflows<'input>>,
        codeowners: &'input [String],
    ) -> Result<AllocatedPullRequest<'a, 'input>, PullRequestError> {
        let (mut tx, writer) = Store::authorize_discussion(
            self.tx,
            repo,
            actor,
            credential,
            DiscussionLock::PullRequest,
        )
        .await?;
        if writer != dispatch.is_some() {
            // A change of role invalidates the caller's CI planning decision.
            return Err(PullRequestError::Changed);
        }
        let pr = insert_pull_request(&mut tx, repo.id, actor, new, None, &now()).await?;
        let dispatch = dispatch.filter(|plan| !plan.workflows.is_empty());
        Ok(AllocatedPullRequest {
            pending: PendingPullRequest {
                store: self.store,
                tx,
                pr,
                dispatch: dispatch.is_some(),
            },
            repo,
            actor,
            dispatch,
            codeowners,
        })
    }
}

impl<'a> AllocatedPullRequest<'a, '_> {
    pub async fn prepare(mut self) -> Result<PendingPullRequest<'a>, PullRequestError> {
        let PendingPullRequest { tx, pr, .. } = &mut self.pending;
        let at = &pr.created_at;
        request_reviews(tx, self.repo, pr, self.codeowners, at).await?;
        emit_lifecycle(tx, self.repo, pr, self.actor, "pr.opened", at).await?;
        if let Some(plan) = self.dispatch {
            enqueue_lifecycle_workflows(tx, pr, at, &plan).await?;
        }
        Ok(self.pending)
    }
}

impl PendingPullRequest<'_> {
    pub async fn commit(self) -> Result<PullRequest, PullRequestError> {
        self.tx
            .commit()
            .await
            .context("commit pull request creation")?;
        if self.dispatch {
            self.store.runner_dispatch.notify_one();
        }
        Ok(self.pr)
    }
}

impl Store {
    pub async fn begin_pull_request_creation(
        &self,
    ) -> Result<PullRequestCreation<'_>, PullRequestError> {
        let tx = self
            .begin_storage_transaction()
            .await
            .context("begin pull request creation")?;
        Ok(PullRequestCreation { store: self, tx })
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
            .begin_discussion(repo, actor, credential, DiscussionLock::PullRequest)
            .await?;
        let mut pr = lock_pull_request(&mut tx, repo.id, observed.number).await?;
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
                pr.state = "closed".into();
                pr.merge_commit = None;
                pr.closed_at = Some(at.clone());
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
                pr.state = "open".into();
                pr.merge_commit = None;
                pr.closed_at = None;
                if let Some(dispatch) = dispatch.as_ref() {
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
                pr.is_draft = draft;
            }
            _ => return Err(PullRequestError::InvalidState),
        }
        pr.updated_at = at;
        tx.commit().await.context("commit pull request state")?;
        if dispatch.is_some_and(|plan| !plan.workflows.is_empty()) {
            self.runner_dispatch.notify_one();
        }
        Ok(pr)
    }

    pub async fn add_pull_request_comment(
        &self,
        repo: &ReadableRepository,
        number: i64,
        actor: &Identity,
        credential: AccountCredential<'_>,
        body: &str,
        mentions: &[String],
    ) -> Result<PullRequestComment, PullRequestError> {
        let (mut tx, _) = self
            .begin_discussion(repo, actor, credential, DiscussionLock::PullRequest)
            .await?;
        let lock = tx.locking_sql(
            "SELECT id FROM pull_requests WHERE repo_id = $1 AND number = $2",
            "SELECT id FROM pull_requests WHERE repo_id = $1 AND number = $2 FOR UPDATE",
        );
        let pr_id: i64 = storage_query!(
            &mut tx,
            sqlx::query_scalar(lock).bind(repo.id).bind(number),
            fetch_optional
        )?
        .ok_or(PullRequestError::NotFound)?;
        let created_at = now();
        let id: i64 = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO pr_comments
            (pr_id, author_id, body, created_at) VALUES ($1, $2, $3, $4) RETURNING id"
            )
            .bind(pr_id)
            .bind(actor.id)
            .bind(body)
            .bind(&created_at),
            fetch_one
        )?;
        storage_query!(
            &mut tx,
            sqlx::query("UPDATE pull_requests SET updated_at = $2 WHERE id = $1")
                .bind(pr_id)
                .bind(&created_at),
            execute
        )?;
        notify_comment(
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
        Ok(PullRequestComment {
            id,
            author: actor.username.clone(),
            body: body.into(),
            created_at,
        })
    }
}

const NEXT_NUMBER: &str = "INSERT INTO repo_counters (repo_id, next_pr) VALUES ($1, 2)
    ON CONFLICT(repo_id) DO UPDATE SET next_pr = repo_counters.next_pr + 1
    RETURNING next_pr - 1 AS number";

pub(crate) async fn next_pull_request_number(
    tx: &mut UploadTransaction,
    repo_id: i64,
) -> Result<i64> {
    Ok(storage_query!(
        tx,
        sqlx::query_scalar(NEXT_NUMBER).bind(repo_id),
        fetch_one
    )?)
}

pub(super) async fn insert_pull_request(
    tx: &mut UploadTransaction,
    repo_id: i64,
    actor: &Identity,
    new: NewPullRequest<'_>,
    source_repo_id: Option<i64>,
    at: &str,
) -> Result<PullRequest> {
    const INSERT: &str = super::returning_pr!(
        "INSERT INTO pull_requests (repo_id, number, title, description,
        source_branch, target_branch, state, author_id, created_at, updated_at, is_draft, source_repo_id)
        SELECT $1, number, $2, $3, $4, $5, 'open', $6, $7, $7, $8, $9 FROM allocated",
        "CAST($10 AS TEXT)"
    );
    macro_rules! insert {
        ($allocation:expr) => {
            sqlx::query_as(sqlx::AssertSqlSafe(format!(
                "WITH allocated AS ({}) {INSERT}",
                $allocation
            )))
            .bind(repo_id)
            .bind(new.title)
            .bind(new.description)
            .bind(new.source_branch)
            .bind(new.target_branch)
            .bind(actor.id)
            .bind(at)
            .bind(i64::from(new.is_draft))
            .bind(source_repo_id)
            .bind(&actor.username)
        };
    }
    match tx {
        UploadTransaction::Sqlite(db) => {
            let number: i64 = sqlx::query_scalar(NEXT_NUMBER)
                .bind(repo_id)
                .fetch_one(&mut **db)
                .await?;
            insert!("SELECT $11 AS number")
                .bind(number)
                .fetch_one(&mut **db)
                .await
        }
        UploadTransaction::Postgres(db) => insert!(NEXT_NUMBER).fetch_one(&mut **db).await,
    }
    .context("insert pull request")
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
    const ACTIVITY: &str = "INSERT INTO activity_log (repo_id, actor_id, kind, payload, created_at)
        VALUES ($1, $2, $3, $4, $5)";
    let access = crate::discussion_notifications::CAN_READ_DISCUSSION;
    let fields = tx.locking_sql("$3,$4", "$6,$7");
    let notify = format!(
        "INSERT INTO notifications(user_id, repo_id, kind, summary, url, created_at, mail_due_ms)
        SELECT w.user_id,r.id,'pr.opened',{fields},$5,0 FROM watches w JOIN repos r ON r.id=w.repo_id
        JOIN users u ON u.id=w.user_id WHERE r.id=$1 AND u.id<>$2 AND {access}"
    );
    let summary = format!("{} opened PR #{}: {}", actor.username, pr.number, pr.title);
    let url = discussion_path(repo, "prs", pr.number);
    let hooks = match tx {
        UploadTransaction::Postgres(db) => {
            let sql = format!(
                "WITH activity AS ({ACTIVITY}), notified AS ({notify} AND $3='pr.opened')
                {ACTIVE_SUBSCRIPTIONS} FOR SHARE"
            );
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(actor.id)
                .bind(kind)
                .bind(payload.to_string())
                .bind(at)
                .bind(summary)
                .bind(url)
                .fetch_all(&mut **db)
                .await?
        }
        UploadTransaction::Sqlite(db) => {
            sqlx::query(ACTIVITY)
                .bind(repo.id)
                .bind(actor.id)
                .bind(kind)
                .bind(payload.to_string())
                .bind(at)
                .execute(&mut **db)
                .await?;
            if kind == "pr.opened" {
                sqlx::query(sqlx::AssertSqlSafe(notify))
                    .bind(repo.id)
                    .bind(actor.id)
                    .bind(summary)
                    .bind(url)
                    .bind(at)
                    .execute(&mut **db)
                    .await?;
            }
            return enqueue_webhooks_in_transaction(tx, repo.id, kind, &payload).await;
        }
    };
    enqueue_subscriptions(tx, repo.id, kind, &payload, &hooks, None).await
}

async fn enqueue_lifecycle_workflows(
    tx: &mut UploadTransaction,
    pr: &PullRequest,
    at: &str,
    dispatch: &PullRequestWorkflows<'_>,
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
