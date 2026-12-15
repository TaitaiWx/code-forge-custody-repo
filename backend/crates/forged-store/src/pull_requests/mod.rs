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
};

pub use auto_merge::{ArmedPullRequest, AutoMergeArmOutcome, AutoMergeSettings};
pub use cross_fork::{CrossForkChange, CrossForkError, CrossForkReservation, CrossForkSnapshot};
pub use lifecycle::{NewPullRequest, PullRequestChange, PullRequestWorkflows};

const SELECT_PR: &str = "SELECT p.id, p.repo_id, p.number, p.title, p.description, p.source_branch,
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

#[derive(sqlx::FromRow)]
struct Scope {
    owner_id: i64,
    org_id: Option<i64>,
    namespace: String,
    name: String,
    default_branch: String,
    private: bool,
    archived: bool,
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
        use PullRequestError::*;
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin repository discussion change")?;
        let tail = tx.locking_sql("", " FOR NO KEY UPDATE OF r");
        let sql = format!("SELECT r.owner_id, r.org_id, CAST(COALESCE(o.name, u.username) AS TEXT) AS namespace,
            r.name, r.default_branch, r.is_private <> 0 AS private, r.is_archived <> 0 AS archived FROM repos r
            JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
            WHERE r.id = $1 AND r.deleted_at = ''{tail}");
        let scope: Scope = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(repo.id),
            fetch_optional
        )?
        .ok_or(NotFound)?;
        if scope.namespace != repo.namespace
            || scope.name != repo.name
            || scope.default_branch != repo.default_branch
        {
            return Err(Changed);
        }
        let tail = tx.locking_sql("", " FOR SHARE");
        let sql = format!(
            "SELECT CAST(username AS TEXT), is_admin <> 0 FROM users
            WHERE id = $1 AND id > 0 AND deleted_at = '' AND retired_at = ''{tail}"
        );
        let account: Option<(String, bool)> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(actor.id),
            fetch_optional
        )?;
        let (username, site_admin) = account.ok_or(Unauthorized)?;
        if username != actor.username
            || !lock_account_credential(&mut tx, actor.id, credential).await?
        {
            return Err(Unauthorized);
        }
        if !site_admin {
            let maintenance: Option<String> = storage_query!(
                &mut tx,
                sqlx::query_scalar(
                    "SELECT maintenance_msg FROM site_settings WHERE id = 1 AND maintenance <> 0"
                ),
                fetch_optional
            )?;
            if let Some(message) = maintenance {
                return Err(Maintenance(message));
            }
        }
        if site_admin || (scope.org_id.is_none() && scope.owner_id == actor.id) {
            return if scope.archived && !allow_archived {
                Err(Archived)
            } else {
                Ok((tx, true))
            };
        }
        let member: Option<String> = if let Some(organization) = scope.org_id {
            let sql = format!(
                "SELECT role FROM org_members
                 WHERE org_id = $1 AND user_id = $2 AND role <> ''{tail}"
            );
            storage_query!(
                &mut tx,
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(organization)
                    .bind(actor.id),
                fetch_optional
            )?
        } else {
            None
        };
        let sql = format!(
            "SELECT perm FROM repo_collaborators WHERE repo_id = $1 AND user_id = $2{tail}"
        );
        let collaborator: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(actor.id),
            fetch_optional
        )?;
        if scope.private && member.is_none() && collaborator.is_none() {
            return Err(Forbidden);
        }
        if scope.archived && !allow_archived {
            return Err(Archived);
        }
        let writer = matches!(member.as_deref(), Some("owner" | "admin" | "member"))
            || matches!(collaborator.as_deref(), Some("write" | "admin"));
        Ok((tx, writer))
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
