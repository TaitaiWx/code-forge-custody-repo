use anyhow::{Context, Result};

use crate::{
    AccountCredential, Identity, Pool, PullRequestError, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    repository_read::VISIBLE_REPOSITORY_BY_ID,
};

impl Store {
    pub async fn repository_watch_status(&self, repo: i64, actor: i64) -> Result<bool> {
        let sql = format!(
            "WITH visible_repo AS ({VISIBLE_REPOSITORY_BY_ID})
             SELECT EXISTS (SELECT 1 FROM watches w JOIN visible_repo r ON r.id = w.repo_id
             WHERE w.user_id = $2)"
        );
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .fetch_one(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(repo)
                    .bind(actor)
                    .fetch_one(pool)
                    .await
            }
        }
        .context("read repository watch")
    }

    pub async fn set_repository_watch(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        watching: bool,
    ) -> Result<(), PullRequestError> {
        let (mut tx, _) = self
            .begin_repository_discussion(repo, actor, credential, true)
            .await?;
        if watching {
            storage_query!(
                &mut tx,
                sqlx::query(
                    "INSERT INTO watches (user_id, repo_id, created_at) VALUES ($1, $2, $3)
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
                sqlx::query("DELETE FROM watches WHERE user_id = $1 AND repo_id = $2")
                    .bind(actor.id)
                    .bind(repo.id),
                execute
            )?;
        }
        tx.commit().await.context("commit repository watch")?;
        Ok(())
    }
}
