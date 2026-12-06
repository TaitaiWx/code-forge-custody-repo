use anyhow::Context;

use crate::{
    AccountCredential, Identity, PipelineControlError, Pool, ReadableRepository, Store,
    account_credentials::{lock_account_credential, read_account_credential},
    catalog::now,
    ci_cache_storage::{
        CacheStaging, CacheWorkspace, CiCacheEntry, CiCacheUpload, CiCacheUploadError,
        PendingCacheBlob, consume_cache_blob, lock_cache_workspace, reserve_cache_blob,
    },
    lfs_write::{UploadTransaction, storage_query},
    repository_read::VISIBLE_REPOSITORY_BY_ID,
};

pub struct RepositoryCacheReservation {
    upload: CiCacheUpload,
    staging: CacheStaging,
}

#[derive(Debug)]
pub enum RepositoryCacheError {
    Unauthorized,
    ReadForbidden,
    Repository(PipelineControlError),
    Cache(CiCacheUploadError),
    CacheNotFound,
    Unavailable(anyhow::Error),
}

impl From<PipelineControlError> for RepositoryCacheError {
    fn from(error: PipelineControlError) -> Self {
        Self::Repository(error)
    }
}

impl From<CiCacheUploadError> for RepositoryCacheError {
    fn from(error: CiCacheUploadError) -> Self {
        Self::Cache(error)
    }
}

impl From<anyhow::Error> for RepositoryCacheError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl From<sqlx::Error> for RepositoryCacheError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

impl Store {
    pub async fn lookup_repository_cache(
        &self,
        repo: &ReadableRepository,
        actor_id: i64,
        credential: AccountCredential<'_>,
        keys: &[&str],
        version: &str,
    ) -> Result<Option<CiCacheEntry>, RepositoryCacheError> {
        let mut tx = self
            .begin_repository_cache_read(actor_id, credential)
            .await?;
        let (namespace, name) = check_read_access(&mut tx, repo.id, actor_id).await?;
        if namespace != repo.namespace || name != repo.name {
            return Err(PipelineControlError::RepositoryChanged.into());
        }

        // Resolve the exact key followed by each restore key in client order.
        // Both drivers consume one bound value regardless of the key count.
        let requested = serde_json::to_string(keys).context("serialize repository cache keys")?;
        let join = tx.locking_sql(
            "JOIN json_each($3) AS options ON options.value = c.cache_key",
            "JOIN jsonb_array_elements_text(CAST($3 AS JSONB)) WITH ORDINALITY
               AS options(value, position) ON options.value = c.cache_key",
        );
        let order = tx.locking_sql("options.key", "options.position");
        let sql = format!(
            "SELECT c.id, c.cache_key AS key, c.blob_path AS location, c.blob_size AS size, c.sha256
             FROM ci_cache c {join}
             WHERE c.repo_id = $1 AND c.ref_scope = '' AND c.version_hash = $2
             ORDER BY {order} LIMIT 1"
        );
        let hit: Option<CiCacheEntry> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(repo.id)
                .bind(version)
                .bind(&requested),
            fetch_optional
        )?;
        tx.commit().await?;
        if let Some(hit) = &hit {
            self.touch_ci_cache(hit.id).await;
        }
        Ok(hit)
    }

    pub async fn repository_cache_by_id(
        &self,
        id: i64,
        actor_id: i64,
        credential: AccountCredential<'_>,
    ) -> Result<(i64, CiCacheEntry), RepositoryCacheError> {
        let mut tx = self
            .begin_repository_cache_read(actor_id, credential)
            .await?;
        let row: (i64, String, String, i64, String) = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT repo_id, cache_key, blob_path, blob_size, sha256
                 FROM ci_cache WHERE id = $1 AND ref_scope = ''"
            )
            .bind(id),
            fetch_optional
        )?
        .ok_or(RepositoryCacheError::CacheNotFound)?;
        let (repo_id, key, location, size, sha256) = row;
        check_read_access(&mut tx, repo_id, actor_id).await?;
        tx.commit().await?;
        Ok((
            repo_id,
            CiCacheEntry {
                id,
                key,
                location,
                size,
                sha256,
            },
        ))
    }

    pub async fn authorize_repository_cache_download(
        &self,
        repo_id: i64,
        actor_id: i64,
        credential: AccountCredential<'_>,
    ) -> Result<(), RepositoryCacheError> {
        let mut tx = self
            .begin_repository_cache_read(actor_id, credential)
            .await?;
        check_read_access(&mut tx, repo_id, actor_id).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn begin_repository_cache_read(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
    ) -> Result<UploadTransaction, RepositoryCacheError> {
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(pool.begin().await?),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?,
            ),
        };
        if actor_id <= 0 || !read_account_credential(&mut tx, actor_id, credential).await? {
            return Err(RepositoryCacheError::Unauthorized);
        }
        Ok(tx)
    }

    pub async fn stage_repository_cache(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        upload: CiCacheUpload,
        blob: PendingCacheBlob,
    ) -> Result<RepositoryCacheReservation, RepositoryCacheError> {
        upload.validate()?;
        if upload.repo_id != repo.id {
            return Err(CiCacheUploadError::Forbidden.into());
        }
        let (mut tx, workspace, quota) = self
            .begin_repository_cache_change(repo, actor, credential)
            .await?;
        let previous_size = previous_cache_size(&mut tx, &upload, false).await?;
        let growth = upload.size.saturating_sub(previous_size).max(0);
        let staging = reserve_cache_blob(&mut tx, &upload, workspace, quota, growth, blob).await?;
        tx.commit().await?;
        Ok(RepositoryCacheReservation { upload, staging })
    }

    pub async fn publish_repository_cache(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        reservation: &RepositoryCacheReservation,
    ) -> Result<CiCacheEntry, RepositoryCacheError> {
        let upload = &reservation.upload;
        if upload.repo_id != repo.id {
            return Err(CiCacheUploadError::Forbidden.into());
        }
        let (mut tx, workspace, quota) = self
            .begin_repository_cache_change(repo, actor, credential)
            .await?;
        // The old cache may have been evicted or replaced during the object
        // upload. Lock it before calculating growth and swapping metadata.
        let previous_size = previous_cache_size(&mut tx, upload, true).await?;
        consume_cache_blob(&mut tx, upload, &reservation.staging, &workspace).await?;
        workspace
            .check_growth(&mut tx, quota, upload.size.saturating_sub(previous_size))
            .await?;
        let entry = storage_query!(
            &mut tx,
            sqlx::query_as(
                "INSERT INTO ci_cache (repo_id, cache_key, version_hash, ref_scope,
                    blob_path, blob_size, sha256, created_at, last_used_at)
                 VALUES ($1, $2, $3, '', $4, $5, $6, $7, $7)
                 ON CONFLICT (repo_id, cache_key, version_hash) DO UPDATE SET
                    blob_path = excluded.blob_path, blob_size = excluded.blob_size,
                    sha256 = excluded.sha256, last_used_at = excluded.last_used_at
                 WHERE ci_cache.ref_scope = ''
                 RETURNING id, cache_key AS key, blob_path AS location, blob_size AS size, sha256"
            )
            .bind(repo.id)
            .bind(&upload.key)
            .bind(&upload.version)
            .bind(&upload.location)
            .bind(upload.size)
            .bind(&upload.sha256)
            .bind(now()),
            fetch_optional
        )?
        .ok_or(CiCacheUploadError::Conflict)?;
        tx.commit().await?;
        Ok(entry)
    }

    pub async fn cancel_repository_cache(&self, reservation: &RepositoryCacheReservation) {
        self.cancel_cache_staging(&reservation.staging).await;
    }

    async fn begin_repository_cache_change(
        &self,
        repo: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
    ) -> Result<(UploadTransaction, CacheWorkspace, i64), RepositoryCacheError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin repository cache publication")?;
        // Lock quota before the actor and ACL, as membership mutations do.
        tx.lock_repository_change(repo.id).await?;
        let (workspace, quota) = lock_cache_workspace(&mut tx, repo.id).await?;
        tx.authorize_repository_change(repo, actor, false).await?;
        if !lock_account_credential(&mut tx, actor.id, credential).await? {
            return Err(RepositoryCacheError::Unauthorized);
        }
        Ok((tx, workspace, quota))
    }
}

async fn check_read_access(
    tx: &mut UploadTransaction,
    repo_id: i64,
    actor_id: i64,
) -> Result<(String, String), RepositoryCacheError> {
    let sql = format!(
        "SELECT CAST(COALESCE(o.name, owner.username) AS TEXT), r.name,
                EXISTS ({VISIBLE_REPOSITORY_BY_ID})
         FROM repos r JOIN users owner ON owner.id = r.owner_id
         LEFT JOIN orgs o ON o.id = r.org_id WHERE r.id = $1 AND r.deleted_at = ''"
    );
    let scope: Option<(String, String, bool)> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(repo_id)
            .bind(actor_id),
        fetch_optional
    )?;
    let (namespace, name, can_read) = scope.ok_or(PipelineControlError::RepositoryNotFound)?;
    if !can_read {
        return Err(RepositoryCacheError::ReadForbidden);
    }
    Ok((namespace, name))
}

async fn previous_cache_size(
    tx: &mut UploadTransaction,
    upload: &CiCacheUpload,
    lock: bool,
) -> Result<i64, RepositoryCacheError> {
    const MATCH: &str = "SELECT blob_size, ref_scope FROM ci_cache
        WHERE repo_id = $1 AND cache_key = $2 AND version_hash = $3";
    let suffix = if lock {
        tx.locking_sql("", " FOR UPDATE")
    } else {
        ""
    };
    let sql = format!("{MATCH}{suffix}");
    let current: Option<(i64, String)> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(upload.repo_id)
            .bind(&upload.key)
            .bind(&upload.version),
        fetch_optional
    )?;
    match current {
        Some((size, scope)) if scope.is_empty() => Ok(size.max(0)),
        Some(_) => Err(CiCacheUploadError::Conflict.into()),
        None => Ok(0),
    }
}
