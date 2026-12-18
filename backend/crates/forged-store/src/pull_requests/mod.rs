pub(crate) mod auto_merge;
mod cross_fork;
pub(crate) mod lifecycle;

use anyhow::{Context, Result};
use jiff::Timestamp;
use serde::{Serialize, Serializer};

use crate::{
    AccountCredential, Identity, Pool, ReadableRepository, Store,
    account_credentials::lock_account_credential,
    lfs_write::{UploadTransaction, storage_query},
    repository_change::{ChangeGrant, RepositoryLock},
};

pub use auto_merge::{ArmedPullRequest, AutoMergeArmOutcome, AutoMergeSettings};
pub use cross_fork::{CrossForkChange, CrossForkError, CrossForkReservation, CrossForkSnapshot};
pub use lifecycle::{NewPullRequest, PullRequestChange, PullRequestCreation, PullRequestWorkflows};

macro_rules! returning_pr {
    ($statement:literal, $author:literal) => {
        concat!(
            $statement,
            " RETURNING id, repo_id, number, title, description, source_branch, source_repo_id,
            target_branch, state, is_draft <> 0 AS is_draft, author_id, ",
            $author,
            " AS author, github_key, github_base_sha, github_head_sha, merge_event_id,
            NULLIF(merge_commit, '') AS merge_commit, created_at, updated_at, closed_at"
        )
    };
}
pub(crate) use returning_pr;

pub(crate) const SELECT_PR: &str = "SELECT p.id, p.repo_id, p.number, p.title, p.description, p.source_branch,
    p.source_repo_id, p.target_branch, p.state, p.is_draft <> 0 AS is_draft, p.author_id,
    COALESCE(p.github_author, CAST(u.username AS TEXT)) AS author, p.github_key, p.github_base_sha, p.github_head_sha, p.merge_event_id, NULLIF(p.merge_commit, '') AS merge_commit,
    p.created_at, p.updated_at, p.closed_at FROM pull_requests p JOIN users u ON u.id = p.author_id";

#[derive(Debug, Serialize, sqlx::FromRow)]
pub struct PullRequest {
    pub id: i64,
    #[serde(skip)]
    pub repo_id: i64,
    pub number: i64,
    pub title: String,
    pub description: String,
    pub source_branch: String,
    #[serde(skip)]
    pub source_repo_id: Option<i64>,
    pub target_branch: String,
    pub state: String,
    pub is_draft: bool,
    #[serde(skip)]
    pub author_id: i64,
    pub author: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github_key: Option<String>,
    #[serde(skip)]
    pub github_base_sha: Option<String>,
    #[serde(skip)]
    pub github_head_sha: Option<String>,
    #[serde(skip)]
    pub merge_event_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub merge_commit: Option<String>,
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
pub struct PullRequestComment {
    pub id: i64,
    pub author: String,
    pub body: String,
    #[serde(serialize_with = "seconds")]
    pub created_at: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct PullRequestAutoMerge {
    pub style: String,
    pub armed_by: String,
    pub armed_at: String,
    pub head_sha: String,
    pub requires_confirmation: bool,
}

#[derive(Debug)]
pub enum PullRequestError {
    NotFound,
    Changed,
    Forbidden,
    Unauthorized,
    Archived,
    Maintenance(String),
    InvalidState,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for PullRequestError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for PullRequestError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

enum DiscussionLock {
    PullRequest,
    Repository { allow_archived: bool },
}

macro_rules! pr_query {
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

impl Store {
    pub async fn list_pull_requests(&self, repo_id: i64, state: &str) -> Result<Vec<PullRequest>> {
        let sql = format!(
            "{SELECT_PR} WHERE p.repo_id = $1 AND ($2 = 'all' OR p.state = $2)
            ORDER BY p.created_at DESC, p.id DESC"
        );
        pr_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(state),
            fetch_all
        )
        .context("list pull requests")
    }

    pub async fn pull_request(&self, repo_id: i64, number: i64) -> Result<Option<PullRequest>> {
        let sql = format!("{SELECT_PR} WHERE p.repo_id = $1 AND p.number = $2");
        pr_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo_id)
                .bind(number),
            fetch_optional
        )
        .context("read pull request")
    }

    pub async fn pull_request_auto_merge(
        &self,
        repo_id: i64,
        id: i64,
    ) -> Result<Option<PullRequestAutoMerge>> {
        pr_query!(self, sqlx::query_as("SELECT COALESCE(NULLIF(p.auto_merge_style, ''), 'ff') AS style,
            COALESCE(CAST(u.username AS TEXT), '') AS armed_by, COALESCE(p.auto_merge_armed_at, '') AS armed_at,
            p.auto_merge_armed_head_sha AS head_sha, p.auto_merge_armed_head_sha = '' AS requires_confirmation
            FROM pull_requests p LEFT JOIN users u ON u.id = p.auto_merge_by
            WHERE p.repo_id = $1 AND p.id = $2 AND p.auto_merge_enabled = 1")
            .bind(repo_id).bind(id), fetch_optional).context("read pull request auto-merge configuration")
    }

    pub async fn list_pull_request_comments(
        &self,
        repo_id: i64,
        pr_id: i64,
    ) -> Result<Vec<PullRequestComment>> {
        pr_query!(self, sqlx::query_as("SELECT c.id, COALESCE(c.github_author, CAST(u.username AS TEXT)) AS author, c.body, c.created_at
            FROM pr_comments c JOIN pull_requests p ON p.id = c.pr_id JOIN users u ON u.id = c.author_id
            WHERE p.repo_id = $1 AND p.id = $2 ORDER BY c.created_at, c.id")
            .bind(repo_id).bind(pr_id), fetch_all).context("list pull request comments")
    }

    /// Lock the live repository and the presented credential. The result
    /// distinguishes discussion access from write access to the repository.
    pub(crate) async fn begin_pull_request_change(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<(UploadTransaction, bool), PullRequestError> {
        self.begin_repository_discussion(repo, actor, credential, false)
            .await
    }

    pub(crate) async fn begin_repository_discussion(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        allow_archived: bool,
    ) -> Result<(UploadTransaction, bool), PullRequestError> {
        self.begin_discussion(
            repo,
            actor,
            credential,
            DiscussionLock::Repository { allow_archived },
        )
        .await
    }

    async fn begin_discussion(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        lock: DiscussionLock,
    ) -> Result<(UploadTransaction, bool), PullRequestError> {
        let tx = self
            .begin_storage_transaction()
            .await
            .context("begin repository discussion change")?;
        Self::authorize_discussion(tx, repo, actor, credential, lock).await
    }

    async fn authorize_discussion(
        mut tx: UploadTransaction,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        lock: DiscussionLock,
    ) -> Result<(UploadTransaction, bool), PullRequestError> {
        use PullRequestError::*;
        let (lock, allow_archived) = match lock {
            DiscussionLock::PullRequest => (RepositoryLock::Shared, false),
            DiscussionLock::Repository { allow_archived } => {
                (RepositoryLock::Exclusive, allow_archived)
            }
        };
        let scope = tx
            .change_scope(repo.id, actor, Some(lock))
            .await?
            .ok_or(NotFound)?;
        if !scope.matches(repo) {
            return Err(Changed);
        }
        if !scope.active(actor) || !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(Unauthorized);
        }
        if let Some(message) = scope.maintenance {
            return Err(Maintenance(message));
        }
        let grant = scope.grants(&mut tx, actor).await?;
        if scope.private && grant.is_none() {
            return Err(Forbidden);
        }
        if scope.archived && !allow_archived {
            return Err(Archived);
        }
        Ok((
            tx,
            matches!(grant, Some(ChangeGrant::Admin | ChangeGrant::Write)),
        ))
    }
}

pub(crate) async fn lock_pull_request(
    tx: &mut UploadTransaction,
    repo_id: i64,
    number: i64,
) -> Result<PullRequest, PullRequestError> {
    let tail = tx.locking_sql("", " FOR UPDATE OF p");
    let sql = format!("{SELECT_PR} WHERE p.repo_id = $1 AND p.number = $2{tail}");
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(number),
        fetch_optional
    )?
    .ok_or(PullRequestError::NotFound)
}

fn formatted_seconds(value: &str) -> String {
    value
        .parse::<Timestamp>()
        .map(|ts| format!("{ts:.0}"))
        .unwrap_or_else(|_| "0001-01-01T00:00:00Z".into())
}

pub(crate) fn seconds<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&formatted_seconds(value))
}

pub(crate) fn optional_seconds<S: Serializer>(
    value: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value
        .as_deref()
        .map(formatted_seconds)
        .serialize(serializer)
}

#[cfg(test)]
mod tests;
#[cfg(test)]
pub(crate) use tests::verify_pull_request_lifecycle;
