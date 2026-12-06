use anyhow::{Context, Result};

use crate::{
    Identity, PipelineControlError, Pool, ReadableRepository, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

#[derive(sqlx::FromRow)]
pub struct CiSecretEntry {
    pub id: i64,
    pub name: String,
    pub updated_at: String,
}

const ADMIN_REPOSITORY: &str = "
    WITH admin_repository AS (
        SELECT repo.id
        FROM repos repo
        JOIN users actor ON actor.id = $2 AND actor.deleted_at = '' AND actor.retired_at = ''
        LEFT JOIN org_members member ON member.org_id = repo.org_id AND member.user_id = actor.id
        WHERE repo.id = $1 AND repo.deleted_at = ''
          AND (actor.is_admin <> 0
               OR (repo.org_id IS NULL AND repo.owner_id = actor.id)
               OR member.role IN ('owner', 'admin'))
    )";

impl Store {
    pub async fn list_ci_secrets(&self, repo_id: i64, actor_id: i64) -> Result<Vec<CiSecretEntry>> {
        let sql = format!(
            "{ADMIN_REPOSITORY}
             SELECT secret.id, secret.name, secret.updated_at
             FROM ci_secrets secret JOIN admin_repository repo ON repo.id = secret.repo_id
             ORDER BY secret.name"
        );
        macro_rules! list {
            ($pool:expr) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(repo_id)
                    .bind(actor_id)
                    .fetch_all($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => list!(pool),
            Pool::Postgres(pool) => list!(pool),
        }
        .context("list CI secret names")
    }

    pub async fn put_ci_secret(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        name: &str,
        encrypted: &str,
    ) -> Result<i64, PipelineControlError> {
        let (mut tx, can_admin) = self.begin_pipeline_control(repository, actor).await?;
        if !can_admin {
            return Err(PipelineControlError::Forbidden);
        }
        let at = now();
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO ci_secrets (repo_id, name, encrypted, created_at, updated_at)
                 VALUES ($1, $2, $3, $4, $4)
                 ON CONFLICT (repo_id, name) DO UPDATE
                 SET encrypted = excluded.encrypted, updated_at = excluded.updated_at
                 RETURNING id"
            )
            .bind(repository.id)
            .bind(name)
            .bind(encrypted)
            .bind(&at),
            fetch_one
        )
        .context("save encrypted CI secret")?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn delete_ci_secret(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        name: &str,
    ) -> Result<bool, PipelineControlError> {
        let (mut tx, can_admin) = self.begin_pipeline_control(repository, actor).await?;
        if !can_admin {
            return Err(PipelineControlError::Forbidden);
        }
        let deleted: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "DELETE FROM ci_secrets WHERE repo_id = $1 AND name = $2 RETURNING id"
            )
            .bind(repository.id)
            .bind(name),
            fetch_optional
        )
        .context("delete CI secret")?;
        tx.commit().await?;
        Ok(deleted.is_some())
    }
}
