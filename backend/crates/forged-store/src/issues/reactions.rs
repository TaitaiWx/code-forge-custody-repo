use anyhow::Context;
use serde::Serialize;

use crate::{
    AccountCredential, Identity, Pool, PullRequestError, ReadableRepository, RepoRead, Store,
    account_credentials::read_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

#[derive(Clone, Copy)]
pub enum ReactionTarget<'a> {
    PullRequestBody(&'a ReadableRepository, i64),
    IssueBody(&'a ReadableRepository, i64),
    PullRequestComment(i64),
    IssueComment(i64),
    ReviewComment(i64),
}

pub enum ReactionUpdate {
    Add(String),
    Remove(String),
}

#[derive(Debug)]
pub enum ReactionError {
    NotFound,
    UnsupportedEmoji(String),
    Repository(PullRequestError),
}

impl From<PullRequestError> for ReactionError {
    fn from(error: PullRequestError) -> Self {
        Self::Repository(error)
    }
}

impl From<anyhow::Error> for ReactionError {
    fn from(error: anyhow::Error) -> Self {
        Self::Repository(error.into())
    }
}

impl From<sqlx::Error> for ReactionError {
    fn from(error: sqlx::Error) -> Self {
        Self::Repository(error.into())
    }
}

#[derive(Serialize, sqlx::FromRow)]
pub struct ReactionSummary {
    pub emoji: String,
    pub count: i64,
    pub mine: bool,
}

impl<'a> ReactionTarget<'a> {
    fn kind(self) -> &'static str {
        match self {
            Self::PullRequestBody(..) => "pr_body",
            Self::IssueBody(..) => "issue_body",
            Self::PullRequestComment(_) => "pr_comment",
            Self::IssueComment(_) => "issue_comment",
            Self::ReviewComment(_) => "review_comment",
        }
    }

    fn repository(self) -> Option<&'a ReadableRepository> {
        match self {
            Self::PullRequestBody(repository, _) | Self::IssueBody(repository, _) => {
                Some(repository)
            }
            _ => None,
        }
    }

    fn location(self, lock: Option<&UploadTransaction>) -> (String, i64) {
        let (relation, parent, key, id, lock_clause) = match self {
            Self::PullRequestBody(_, number) => {
                ("pull_requests t", "t", "number", number, " FOR SHARE OF t")
            }
            Self::IssueBody(_, number) => ("issues t", "t", "number", number, " FOR SHARE OF t"),
            Self::PullRequestComment(id) => (
                "pr_comments t JOIN pull_requests p ON p.id = t.pr_id",
                "p",
                "id",
                id,
                " FOR SHARE OF t, p",
            ),
            Self::IssueComment(id) => (
                "issue_comments t JOIN issues p ON p.id = t.issue_id",
                "p",
                "id",
                id,
                " FOR SHARE OF t, p",
            ),
            Self::ReviewComment(id) => (
                "pr_review_comments t JOIN pull_requests p ON p.id = t.pr_id",
                "p",
                "id",
                id,
                " FOR SHARE OF t, p",
            ),
        };
        let lock = lock.map_or("", |tx| tx.locking_sql("", lock_clause));
        let repository_scope = if self.repository().is_some() {
            "t.repo_id = $2"
        } else {
            "p.repo_id = COALESCE($2, p.repo_id)"
        };
        (
            format!(
                "SELECT t.id, {parent}.repo_id FROM {relation}
                 WHERE t.{key} = $1 AND {repository_scope}{lock}"
            ),
            id,
        )
    }
}

impl Store {
    pub async fn list_reactions(
        &self,
        target: ReactionTarget<'_>,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<Vec<ReactionSummary>, ReactionError> {
        // Read authorization, target and aggregate from the same snapshot.
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(pool.begin().await?),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?,
            ),
        };
        let active_username: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT CAST(username AS TEXT) FROM users
                 WHERE id = $1 AND id > 0 AND deleted_at = '' AND retired_at = ''"
            )
            .bind(actor.id),
            fetch_optional
        )?;
        if active_username.as_deref() != Some(actor.username.as_str())
            || !read_account_credential(&mut tx, actor.id, credential).await?
        {
            return Err(PullRequestError::Unauthorized.into());
        }
        let repo = target.repository();
        let (id, repo_id) = find_target(&mut tx, target, repo.map(|repo| repo.id), false).await?;
        authorize_read(&mut tx, repo_id, repo, actor.id).await?;
        let rows = summaries(&mut tx, target.kind(), id, actor.id).await?;
        tx.commit().await?;
        Ok(rows)
    }

    pub async fn update_reaction(
        &self,
        target: ReactionTarget<'_>,
        actor: &Identity,
        credential: AccountCredential<'_>,
        update: ReactionUpdate,
    ) -> Result<Vec<ReactionSummary>, ReactionError> {
        let discovered;
        let repo = match target.repository() {
            Some(repo) => repo,
            None => {
                discovered = self.reaction_comment_repository(target, actor.id).await?;
                &discovered
            }
        };
        let (mut tx, _) = self
            .begin_repository_discussion(repo, actor, credential, true)
            .await?;
        // The comment may have been removed while we waited for repository access.
        let (id, _) = find_target(&mut tx, target, Some(repo.id), true).await?;
        let kind = target.kind();
        match update {
            ReactionUpdate::Add(emoji) => {
                if !matches!(
                    emoji.as_str(),
                    "+1" | "-1" | "heart" | "tada" | "rocket" | "eyes" | "confused" | "laugh"
                ) {
                    return Err(ReactionError::UnsupportedEmoji(emoji));
                }
                storage_query!(
                    &mut tx,
                    sqlx::query(
                        "INSERT INTO reactions (target_kind, target_id, user_id, emoji, created_at)
                         VALUES ($1, $2, $3, $4, $5)
                         ON CONFLICT (target_kind, target_id, user_id, emoji) DO NOTHING"
                    )
                    .bind(kind)
                    .bind(id)
                    .bind(actor.id)
                    .bind(emoji)
                    .bind(now()),
                    execute
                )?;
            }
            ReactionUpdate::Remove(emoji) => {
                storage_query!(
                    &mut tx,
                    sqlx::query(
                        "DELETE FROM reactions
                         WHERE target_kind = $1 AND target_id = $2 AND user_id = $3 AND emoji = $4"
                    )
                    .bind(kind)
                    .bind(id)
                    .bind(actor.id)
                    .bind(emoji),
                    execute
                )?;
            }
        }
        let rows = summaries(&mut tx, kind, id, actor.id).await?;
        tx.commit().await?;
        Ok(rows)
    }

    async fn reaction_comment_repository(
        &self,
        target: ReactionTarget<'_>,
        actor_id: i64,
    ) -> Result<ReadableRepository, ReactionError> {
        let (location, id) = target.location(None);
        let sql = format!(
            "SELECT r.id, CAST(COALESCE(o.name, u.username) AS TEXT), r.name
             FROM ({location}) AS target
             JOIN repos r ON r.id = target.repo_id AND r.deleted_at = ''
             JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id"
        );
        macro_rules! lookup {
            ($pool:expr) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(id)
                    .bind(None::<i64>)
                    .fetch_optional($pool)
                    .await
            };
        }
        let location: Option<(i64, String, String)> = match &self.pool {
            Pool::Sqlite(pool) => lookup!(pool),
            Pool::Postgres(pool) => lookup!(pool),
        }
        .context("locate reaction comment repository")?;
        let (repo_id, namespace, name) = location.ok_or(ReactionError::NotFound)?;
        match self
            .read_repository(&namespace, &name, Some(actor_id))
            .await?
        {
            RepoRead::Allowed(repo) if repo.id == repo_id => Ok(repo),
            _ => Err(ReactionError::NotFound),
        }
    }
}

async fn find_target(
    tx: &mut UploadTransaction,
    target: ReactionTarget<'_>,
    repo_id: Option<i64>,
    lock: bool,
) -> Result<(i64, i64), ReactionError> {
    let (sql, key) = target.location(lock.then_some(&*tx));
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(key)
            .bind(repo_id),
        fetch_optional
    )
    .context("locate reaction target")?
    .ok_or(ReactionError::NotFound)
}

async fn authorize_read(
    tx: &mut UploadTransaction,
    repository_id: i64,
    expected: Option<&ReadableRepository>,
    actor_id: i64,
) -> Result<(), ReactionError> {
    let scope: Option<(String, String, bool)> = storage_query!(
        tx,
        sqlx::query_as(
            "SELECT CAST(COALESCE(o.name, repo_owner.username) AS TEXT), r.name,
                    (r.is_private = 0 OR viewer.is_admin <> 0
                      OR (r.org_id IS NULL AND r.owner_id = viewer.id)
                      OR EXISTS (SELECT 1 FROM org_members m
                                 WHERE m.org_id = r.org_id AND m.user_id = viewer.id AND m.role <> '')
                      OR EXISTS (SELECT 1 FROM repo_collaborators c
                                 WHERE c.repo_id = r.id AND c.user_id = viewer.id))
             FROM repos r JOIN users repo_owner ON repo_owner.id = r.owner_id
             LEFT JOIN orgs o ON o.id = r.org_id JOIN users viewer ON viewer.id = $2
             WHERE r.id = $1 AND r.deleted_at = ''"
        )
        .bind(repository_id)
        .bind(actor_id),
        fetch_optional
    )
    .context("authorize reaction target read")?;
    let (namespace, name, allowed) = scope.ok_or(ReactionError::NotFound)?;
    if expected.is_some_and(|repo| repo.namespace != namespace || repo.name != name) {
        return Err(ReactionError::NotFound);
    }
    if !allowed {
        return Err(PullRequestError::Forbidden.into());
    }
    Ok(())
}

async fn summaries(
    tx: &mut UploadTransaction,
    kind: &str,
    target_id: i64,
    actor_id: i64,
) -> Result<Vec<ReactionSummary>, ReactionError> {
    Ok(storage_query!(
        tx,
        sqlx::query_as(
            "SELECT emoji, COUNT(*) AS count,
                    SUM(CASE WHEN user_id = $3 THEN 1 ELSE 0 END) > 0 AS mine
             FROM reactions WHERE target_kind = $1 AND target_id = $2
             GROUP BY emoji ORDER BY count DESC, emoji"
        )
        .bind(kind)
        .bind(target_id)
        .bind(actor_id),
        fetch_all
    )
    .context("list reaction summaries")?)
}
