mod boards;
mod metadata;
mod reactions;

pub use boards::{
    IssueBoard, IssueBoardCardPlacement, IssueBoardColumn, IssueBoardDetail, NewIssueBoardColumn,
};
pub use metadata::{IssueMetadataError, LabelTarget, RepositoryLabel, RepositoryMilestone};
pub use reactions::{ReactionError, ReactionSummary, ReactionTarget, ReactionUpdate};

use anyhow::{Context, Result};
use serde::Serialize;

use crate::{
    AccountCredential, Identity, PipelineControlError, Pool, PullRequestError, ReadableRepository,
    Store,
    catalog::now,
    discussion_notifications::{
        CAN_WRITE_DISCUSSION, CommentDiscussion, discussion_path, notify_comment,
    },
    lfs_write::{UploadTransaction, storage_query},
    pull_requests::{optional_seconds, seconds},
    repository_read::VISIBLE_REPOSITORY_BY_ID,
    webhooks::enqueue_webhooks_in_transaction,
};

const SELECT_ISSUE: &str = "SELECT i.id, i.author_id, i.assignee_id,
    (SELECT CAST(a.username AS TEXT) FROM users a WHERE a.id=i.assignee_id AND a.deleted_at='' AND a.retired_at='') AS assignee, i.number, i.title, i.description, i.state,
    COALESCE(i.github_author, CAST(u.username AS TEXT)) AS author, i.github_key, i.created_at, i.updated_at, i.closed_at
    FROM issues i JOIN users u ON u.id = i.author_id";

#[derive(Serialize, sqlx::FromRow)]
pub struct Issue {
    pub id: i64,
    pub number: i64,
    pub title: String,
    pub description: String,
    pub state: String,
    pub author: String,
    #[serde(skip)]
    author_id: i64,
    #[serde(skip)]
    assignee_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub assignee: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_key: Option<String>,
    #[serde(serialize_with = "seconds")]
    pub created_at: String,
    #[serde(serialize_with = "seconds")]
    pub updated_at: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "optional_seconds"
    )]
    pub closed_at: Option<String>,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct IssueComment {
    pub id: i64,
    pub author: String,
    pub body: String,
    #[serde(serialize_with = "seconds")]
    pub created_at: String,
}

#[derive(Clone, Copy)]
pub enum IssueChange<'a> {
    Assign(Option<&'a str>),
    Close,
    Reopen,
}

macro_rules! issue_query {
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

pub enum DiscussionKind {
    Issue,
    PullRequest,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct DiscussionSummary {
    pub id: i64,
    pub number: i64,
    title: String,
    state: String,
    author: String,
    #[serde(serialize_with = "seconds")]
    created_at: String,
    #[serde(skip)]
    pub source_repo_id: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_branch: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target_branch: Option<String>,
}

pub mod work_tracking;
pub use IssuePlanningError as IssueBoardError;

#[derive(Debug)]
pub enum IssuePlanningError {
    Repository(PipelineControlError),
    CredentialChanged,
    NotFound(&'static str),
    Invalid(&'static str),
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for IssuePlanningError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for IssuePlanningError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

impl Store {
    async fn issue_snapshot(&self) -> Result<UploadTransaction> {
        Ok(match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(pool.begin().await?),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?,
            ),
        })
    }

    pub async fn discussion_summaries(
        &self,
        kind: DiscussionKind,
        repo: i64,
        actor: Option<i64>,
        state: &str,
        before: i64,
        limit: u16,
    ) -> Result<Vec<DiscussionSummary>> {
        let (table, branches) = match kind {
            DiscussionKind::Issue => (
                "issues",
                "CAST(NULL AS BIGINT) AS source_repo_id,
                CAST(NULL AS TEXT) AS source_branch, CAST(NULL AS TEXT) AS target_branch",
            ),
            DiscussionKind::PullRequest => (
                "pull_requests",
                "d.source_repo_id, d.source_branch, d.target_branch",
            ),
        };
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT d.id, d.number, d.title, d.state, COALESCE(d.github_author, CAST(u.username AS TEXT)) AS author,
                    d.created_at, {branches}
             FROM {table} d JOIN visible_repo r ON r.id = d.repo_id JOIN users u ON u.id = d.author_id
             WHERE d.repo_id = $1 AND ($3 = 'all' OR d.state = $3) AND d.number < $4
             ORDER BY d.number DESC LIMIT $5"
        );
        issue_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo)
                .bind(actor.unwrap_or(0))
                .bind(state)
                .bind(before)
                .bind(i64::from(limit)),
            fetch_all
        )
        .context("list discussion summaries")
    }

    pub async fn repository_issues(
        &self,
        repo: i64,
        actor: Option<i64>,
        state: &str,
    ) -> Result<Vec<Issue>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID}) {SELECT_ISSUE}
             JOIN visible_repo r ON r.id = i.repo_id
             WHERE ($3 = 'all' OR i.state = $3) ORDER BY i.number DESC"
        );
        issue_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo)
                .bind(actor.unwrap_or(0))
                .bind(state),
            fetch_all
        )
        .context("list repository issues")
    }

    pub async fn repository_issue(
        &self,
        repo: i64,
        actor: Option<i64>,
        number: i64,
    ) -> Result<Option<Issue>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID}) {SELECT_ISSUE}
             JOIN visible_repo r ON r.id = i.repo_id WHERE i.number = $3"
        );
        issue_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo)
                .bind(actor.unwrap_or(0))
                .bind(number),
            fetch_optional
        )
        .context("read repository issue")
    }

    pub async fn repository_issue_comments(
        &self,
        repo: i64,
        actor: Option<i64>,
        issue: i64,
    ) -> Result<Vec<IssueComment>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT c.id, COALESCE(c.github_author, CAST(u.username AS TEXT)) AS author, c.body, c.created_at
             FROM issue_comments c JOIN issues i ON i.id = c.issue_id
             JOIN visible_repo r ON r.id = i.repo_id JOIN users u ON u.id = c.author_id
             WHERE i.id = $3 ORDER BY c.created_at, c.id"
        );
        issue_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo)
                .bind(actor.unwrap_or(0))
                .bind(issue),
            fetch_all
        )
        .context("list issue comments")
    }

    pub async fn create_issue(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        title: &str,
        description: &str,
    ) -> Result<Issue, PullRequestError> {
        let (mut tx, _) = self
            .begin_repository_discussion(repo, actor, credential, true)
            .await?;
        let number = allocate_issue_number(&mut tx, repo.id).await?;
        let at = now();
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO issues (repo_id, number, title, description, state,
                         author_id, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, 'open', $5, $6, $6)"
            )
            .bind(repo.id)
            .bind(number)
            .bind(title)
            .bind(description)
            .bind(actor.id)
            .bind(&at),
            execute
        )?;
        let issue = lock_issue(&mut tx, repo.id, number).await?;
        emit_issue(&mut tx, repo, &issue, "issue.opened").await?;
        tx.commit().await.context("commit issue creation")?;
        Ok(issue)
    }

    pub async fn change_issue(
        &self,
        repo: &ReadableRepository,
        number: i64,
        actor: &Identity,
        credential: AccountCredential<'_>,
        change: IssueChange<'_>,
    ) -> Result<Issue, PullRequestError> {
        let (mut tx, writer) = self
            .begin_repository_discussion(repo, actor, credential, false)
            .await?;
        let mut issue = lock_issue(&mut tx, repo.id, number).await?;
        if !writer && (actor.id != issue.author_id || matches!(change, IssueChange::Assign(_))) {
            return Err(PullRequestError::Forbidden);
        }
        let state = match change {
            IssueChange::Assign(user) => {
                let result = assign_issue(&mut tx, repo, actor, issue, user).await?;
                tx.commit().await.context("commit issue assignment")?;
                return Ok(result);
            }
            IssueChange::Close => "closed",
            IssueChange::Reopen => "open",
        };
        if issue.state == state {
            tx.commit().await?;
            return Ok(issue);
        }
        let at = now();
        let closed_at = matches!(change, IssueChange::Close).then_some(at.as_str());
        storage_query!(
            &mut tx,
            sqlx::query(
                "UPDATE issues SET state = $3, updated_at = $4, closed_at = $5
                         WHERE repo_id = $1 AND id = $2"
            )
            .bind(repo.id)
            .bind(issue.id)
            .bind(state)
            .bind(&at)
            .bind(closed_at),
            execute
        )?;
        crate::notifications::Event::Issue
            .notify(&mut tx, issue.id, actor.id, &at)
            .await?;
        issue.state = state.to_owned();
        issue.closed_at = closed_at.map(str::to_owned);
        issue.updated_at = at;
        let event = if issue.closed_at.is_some() {
            "issue.closed"
        } else {
            "issue.reopened"
        };
        emit_issue(&mut tx, repo, &issue, event).await?;
        tx.commit().await.context("commit issue state change")?;
        Ok(issue)
    }

    pub async fn add_issue_comment(
        &self,
        repo: &ReadableRepository,
        number: i64,
        actor: &Identity,
        credential: AccountCredential<'_>,
        body: &str,
        mentions: &[String],
    ) -> Result<IssueComment, PullRequestError> {
        let (mut tx, _) = self
            .begin_repository_discussion(repo, actor, credential, true)
            .await?;
        let issue = lock_issue(&mut tx, repo.id, number).await?;
        let created_at = now();
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO issue_comments (issue_id, author_id, body, created_at)
                                VALUES ($1, $2, $3, $4) RETURNING id"
            )
            .bind(issue.id)
            .bind(actor.id)
            .bind(body)
            .bind(&created_at),
            fetch_one
        )?;
        storage_query!(
            &mut tx,
            sqlx::query("UPDATE issues SET updated_at = $3 WHERE repo_id = $1 AND id = $2")
                .bind(repo.id)
                .bind(issue.id)
                .bind(&created_at),
            execute
        )?;
        notify_comment(
            &mut tx,
            repo,
            actor,
            CommentDiscussion::Issue(number),
            body,
            mentions,
            &created_at,
        )
        .await?;
        tx.commit().await.context("commit issue comment")?;
        Ok(IssueComment {
            id,
            author: actor.username.clone(),
            body: body.to_owned(),
            created_at,
        })
    }
}

pub(crate) async fn allocate_issue_number(tx: &mut UploadTransaction, repo: i64) -> Result<i64> {
    storage_query!(
        &mut *tx,
        sqlx::query(
            "INSERT INTO repo_counters (repo_id) VALUES ($1)
                     ON CONFLICT(repo_id) DO NOTHING"
        )
        .bind(repo),
        execute
    )?;
    storage_query!(
        tx,
        sqlx::query_scalar(
            "UPDATE repo_counters SET next_issue = next_issue + 1
                            WHERE repo_id = $1 RETURNING next_issue - 1"
        )
        .bind(repo),
        fetch_one
    )
    .context("allocate repository issue number")
}

async fn assign_issue(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    actor: &Identity,
    issue: Issue,
    user: Option<&str>,
) -> Result<Issue, PullRequestError> {
    let assignee: Option<i64> = if let Some(username) = user {
        let name = tx.locking_sql("$2", "CAST($2 AS citext)");
        let sql = format!(
            "SELECT u.id FROM repos r JOIN users u ON u.username={name}
            LEFT JOIN org_members m ON m.org_id=r.org_id AND m.user_id=u.id
            LEFT JOIN repo_collaborators c ON c.repo_id=r.id AND c.user_id=u.id
            WHERE r.id=$1 AND u.id>0 AND {CAN_WRITE_DISCUSSION}"
        );
        Some(
            storage_query!(
                tx,
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(repo.id)
                    .bind(username),
                fetch_optional
            )?
            .ok_or(PullRequestError::NotFound)?,
        )
    } else {
        None
    };
    if assignee == issue.assignee_id {
        return Ok(issue);
    }
    let at = now();
    storage_query!(
        tx,
        sqlx::query("UPDATE issues SET assignee_id=$1,updated_at=$2 WHERE id=$3")
            .bind(assignee)
            .bind(&at)
            .bind(issue.id),
        execute
    )?;
    if let Some(id) = assignee.filter(|id| *id != actor.id) {
        storage_query!(
            tx,
            sqlx::query(
                "INSERT INTO notifications(user_id,repo_id,kind,summary,url,created_at,mail_due_ms)
            VALUES($1,$2,'issue.assigned',$3,$4,$5,0)"
            )
            .bind(id)
            .bind(repo.id)
            .bind(format!("Assigned issue #{}: {}", issue.number, issue.title))
            .bind(discussion_path(repo, "issues", issue.number))
            .bind(&at),
            execute
        )?;
    }
    let updated = lock_issue(tx, repo.id, issue.number).await?;
    emit_issue(
        tx,
        repo,
        &updated,
        if assignee.is_some() {
            "issue.assigned"
        } else {
            "issue.unassigned"
        },
    )
    .await?;
    Ok(updated)
}

async fn lock_issue(
    tx: &mut UploadTransaction,
    repo: i64,
    number: i64,
) -> Result<Issue, PullRequestError> {
    let lock = tx.locking_sql("", " FOR UPDATE OF i");
    let sql = format!("{SELECT_ISSUE} WHERE i.repo_id = $1 AND i.number = $2{lock}");
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo)
            .bind(number),
        fetch_optional
    )?
    .ok_or(PullRequestError::NotFound)
}

async fn emit_issue(
    tx: &mut UploadTransaction,
    repo: &ReadableRepository,
    issue: &Issue,
    event: &str,
) -> Result<()> {
    let body = serde_json::json!({
        "issue": issue, "repo": {"id": repo.id, "owner": repo.namespace, "name": repo.name},
    });
    enqueue_webhooks_in_transaction(tx, repo.id, event, &body).await
}
