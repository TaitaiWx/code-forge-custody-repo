use anyhow::Context;
use serde_json::json;

use super::{PushMirrorConfig, PushMirrorError, PushMirrorView, VIEW_COLUMNS};
use crate::{
    AccountCredential, CiRequestContext, Identity, PipelineControlError, Pool, ReadableRepository,
    Store,
    account_credentials::{lock_account_credential, read_account_credential},
    lfs_write::{UploadTransaction, storage_query},
    repository_protections::audit_repository_change,
};

const MIRROR_LIMIT: i64 = 10;

impl Store {
    pub async fn list_push_mirrors(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<Vec<PushMirrorView>, PushMirrorError> {
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => {
                UploadTransaction::Sqlite(pool.begin().await.context("begin push mirror read")?)
            }
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await
                    .context("begin push mirror read")?,
            ),
        };
        let scope: Option<(String, String, bool)> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT CAST(COALESCE(o.name, repo_owner.username) AS TEXT), r.name,
                        (actor.is_admin <> 0 OR (r.org_id IS NULL AND r.owner_id = actor.id)
                         OR COALESCE(m.role IN ('owner', 'admin'), FALSE))
                 FROM repos r JOIN users repo_owner ON repo_owner.id = r.owner_id
                 LEFT JOIN orgs o ON o.id = r.org_id
                 JOIN users actor ON actor.id = $2 AND actor.id > 0
                    AND actor.deleted_at = '' AND actor.retired_at = ''
                    AND CAST(actor.username AS TEXT) = $3
                 LEFT JOIN org_members m ON m.org_id = r.org_id AND m.user_id = actor.id
                 WHERE r.id = $1 AND r.deleted_at = ''"
            )
            .bind(repo.id)
            .bind(actor.id)
            .bind(&actor.username),
            fetch_optional
        )
        .context("check push mirror read access")?;
        let (namespace, name, admin) = scope.ok_or(PipelineControlError::RepositoryNotFound)?;
        if namespace != repo.namespace || name != repo.name {
            return Err(PipelineControlError::RepositoryChanged.into());
        }
        if !admin {
            return Err(PipelineControlError::Forbidden.into());
        }
        if !read_account_credential(&mut tx, actor.id, credential).await? {
            return Err(PushMirrorError::Unauthorized);
        }

        let sql =
            format!("SELECT {VIEW_COLUMNS} FROM repo_push_mirrors WHERE repo_id = $1 ORDER BY id");
        let mirrors = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(repo.id),
            fetch_all
        )
        .context("list repository push mirrors")?;
        tx.commit().await.context("commit push mirror read")?;
        Ok(mirrors)
    }

    pub async fn create_push_mirror(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        config: &PushMirrorConfig,
    ) -> Result<PushMirrorView, PushMirrorError> {
        let mut tx = self
            .begin_push_mirror_change(repo, request, credential)
            .await?;
        let count: i64 = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT COUNT(*) FROM repo_push_mirrors WHERE repo_id = $1")
                .bind(repo.id),
            fetch_one
        )
        .context("count repository push mirrors")?;
        if count >= MIRROR_LIMIT {
            return Err(PushMirrorError::Limit);
        }

        let sql = format!(
            "INSERT INTO repo_push_mirrors
                (repo_id, url, username, credential, enabled, status, prune_deleted, overwrite_diverged)
             VALUES ($1, $2, $3, $4, $5, CASE WHEN $5 = 1 THEN 'pending' ELSE 'paused' END, $6, $7)
             ON CONFLICT(repo_id, url) DO NOTHING RETURNING {VIEW_COLUMNS}"
        );
        let mirror: Option<PushMirrorView> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(&config.url)
                .bind(&config.username)
                .bind(&config.credential)
                .bind(i32::from(config.enabled))
                .bind(i32::from(config.prune_deleted))
                .bind(i32::from(config.overwrite_diverged)),
            fetch_optional
        )
        .context("create repository push mirror")?;
        let mirror = mirror.ok_or(PushMirrorError::Exists)?;
        commit_change(tx, repo, request, mirror.id, "repo.push_mirror.create").await?;
        Ok(mirror)
    }

    /// Caller holds the repository location and push mirror locks.
    pub async fn update_push_mirror(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        id: i64,
        config: &PushMirrorConfig,
    ) -> Result<PushMirrorView, PushMirrorError> {
        let mut tx = self
            .begin_push_mirror_change(repo, request, credential)
            .await?;
        let sql = format!(
            "UPDATE repo_push_mirrors SET username = $4, credential = $5, enabled = $6,
                    prune_deleted = $7, overwrite_diverged = $8,
                    status = CASE WHEN $6 = 1 THEN 'pending' ELSE 'paused' END,
                    last_error = '', failures = 0, due_at_ms = 0,
                    requested_generation = requested_generation + 1
             WHERE repo_id = $1 AND id = $2 AND url = $3 RETURNING {VIEW_COLUMNS}"
        );
        let mirror: Option<PushMirrorView> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(id)
                .bind(&config.url)
                .bind(&config.username)
                .bind(&config.credential)
                .bind(i32::from(config.enabled))
                .bind(i32::from(config.prune_deleted))
                .bind(i32::from(config.overwrite_diverged)),
            fetch_optional
        )
        .context("update repository push mirror")?;
        let mirror = mirror.ok_or(PushMirrorError::NotFound)?;
        commit_change(tx, repo, request, id, "repo.push_mirror.update").await?;
        Ok(mirror)
    }

    /// Caller holds the repository location and push mirror locks.
    pub async fn delete_push_mirror(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        id: i64,
    ) -> Result<(), PushMirrorError> {
        let mut tx = self
            .begin_push_mirror_change(repo, request, credential)
            .await?;
        let deleted: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "DELETE FROM repo_push_mirrors WHERE repo_id = $1 AND id = $2 RETURNING id"
            )
            .bind(repo.id)
            .bind(id),
            fetch_optional
        )
        .context("delete repository push mirror")?;
        deleted.ok_or(PushMirrorError::NotFound)?;
        commit_change(tx, repo, request, id, "repo.push_mirror.delete").await
    }

    /// Caller holds the repository location and push mirror locks.
    pub async fn request_push_mirror_sync(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
        id: i64,
    ) -> Result<PushMirrorView, PushMirrorError> {
        let mut tx = self
            .begin_push_mirror_change(repo, request, credential)
            .await?;
        let sql = format!(
            "UPDATE repo_push_mirrors SET requested_generation = requested_generation + 1,
                    due_at_ms = 0, status = CASE WHEN status = 'running' THEN status ELSE 'pending' END
             WHERE repo_id = $1 AND id = $2 AND enabled = 1
               AND EXISTS (SELECT 1 FROM repos WHERE id = $1 AND is_archived = 0)
             RETURNING {VIEW_COLUMNS}"
        );
        let mirror: Option<PushMirrorView> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(id),
            fetch_optional
        )
        .context("request push mirror synchronization")?;
        let Some(mirror) = mirror else {
            let exists: bool = storage_query!(
                &mut tx,
                sqlx::query_scalar(
                    "SELECT EXISTS (SELECT 1 FROM repo_push_mirrors WHERE repo_id = $1 AND id = $2)"
                )
                .bind(repo.id)
                .bind(id),
                fetch_one
            )
            .context("check unscheduled push mirror")?;
            return Err(if exists {
                PushMirrorError::Inactive
            } else {
                PushMirrorError::NotFound
            });
        };
        commit_change(tx, repo, request, id, "repo.push_mirror.sync").await?;
        Ok(mirror)
    }

    async fn begin_push_mirror_change(
        &self,
        repo: &ReadableRepository,
        request: &CiRequestContext<'_>,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction, PushMirrorError> {
        let mut tx = self
            .begin_repository_admin_change(repo, request.actor)
            .await?;
        if !lock_account_credential(&mut tx, request.actor.id, credential).await? {
            return Err(PushMirrorError::Unauthorized);
        }
        Ok(tx)
    }
}

async fn commit_change(
    mut tx: UploadTransaction,
    repo: &ReadableRepository,
    request: &CiRequestContext<'_>,
    id: i64,
    action: &str,
) -> Result<(), PushMirrorError> {
    audit_repository_change(&mut tx, repo, request, action, json!({"mirror_id": id})).await?;
    tx.commit().await.context("commit push mirror change")?;
    Ok(())
}
