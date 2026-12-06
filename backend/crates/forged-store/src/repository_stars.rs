use anyhow::{Context, Result};
use serde::Serialize;

use crate::{
    AccountCredential, Identity, Pool, PullRequestError, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    repository_read::VISIBLE_REPOSITORY_BY_ID,
};

#[derive(Serialize, sqlx::FromRow)]
pub struct RepositoryStar {
    starred: bool,
    count: i64,
}

impl Store {
    pub async fn repository_star(&self, repo: i64, actor: i64) -> Result<Option<RepositoryStar>> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT COUNT(s.user_id) AS count,
                    COUNT(CASE WHEN s.user_id = $2 THEN 1 END) <> 0 AS starred
             FROM visible_repo r LEFT JOIN stars s ON s.repo_id = r.id
             GROUP BY r.id"
        );
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read repository star")
    }

    pub async fn set_repository_star(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        starred: bool,
    ) -> Result<RepositoryStar, PullRequestError> {
        let (mut tx, _) = self
            .begin_repository_discussion(repo, actor, credential, true)
            .await?;
        if starred {
            storage_query!(
                &mut tx,
                sqlx::query(
                    "INSERT INTO stars (user_id, repo_id, created_at) VALUES ($1, $2, $3)
                             ON CONFLICT(user_id, repo_id) DO NOTHING"
                )
                .bind(actor.id)
                .bind(repo.id)
                .bind(now()),
                execute
            )?;
        } else {
            storage_query!(
                &mut tx,
                sqlx::query("DELETE FROM stars WHERE user_id = $1 AND repo_id = $2")
                    .bind(actor.id)
                    .bind(repo.id),
                execute
            )?;
        }
        let count = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT COUNT(*) FROM stars WHERE repo_id = $1").bind(repo.id),
            fetch_one
        )?;
        tx.commit().await.context("commit repository star")?;
        Ok(RepositoryStar { starred, count })
    }
}
