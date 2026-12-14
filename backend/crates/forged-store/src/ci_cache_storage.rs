use jiff::{SignedDuration, Timestamp};

use crate::{
    Store,
    lfs_write::{UploadTransaction, storage_query},
};

const RESERVATION_TTL: SignedDuration = SignedDuration::from_mins(30);
const STAGE_TTL: SignedDuration = SignedDuration::from_hours(1);

#[derive(sqlx::FromRow)]
pub struct CiCacheEntry {
    pub id: i64,
    pub key: String,
    pub location: String,
    pub size: i64,
    pub sha256: String,
}

pub struct CiCacheUpload {
    pub repo_id: i64,
    pub key: String,
    pub version: String,
    pub location: String,
    pub size: i64,
    pub sha256: String,
}

#[derive(Debug)]
pub enum CiCacheUploadError {
    Conflict,
    Forbidden,
    InvalidLease,
    Maintenance,
    QuotaExceeded,
    Unavailable(anyhow::Error),
}

impl From<sqlx::Error> for CiCacheUploadError {
    fn from(error: sqlx::Error) -> Self {
        Self::Unavailable(error.into())
    }
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
pub(crate) struct CacheWorkspace {
    id: String,
    org_id: Option<i64>,
}

pub struct PendingCacheBlob {
    repo_id: i64,
    location: String,
    expires_at: i64,
    cleanup_at: i64,
}

impl PendingCacheBlob {
    pub fn location(&self) -> &str {
        &self.location
    }

    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }
}

pub(crate) struct CacheStaging {
    blob: PendingCacheBlob,
    workspace: CacheWorkspace,
    reservation_id: Option<String>,
}

impl CiCacheUpload {
    pub(crate) fn validate(&self) -> Result<(), CiCacheUploadError> {
        if self.key.is_empty()
            || self.version.is_empty()
            || self.size < 0
            || self.sha256.len() != 64
            || !self.sha256.bytes().all(|byte| byte.is_ascii_hexdigit())
            || ci_cache_blob_key(self.repo_id, &self.location).is_none()
        {
            return Err(CiCacheUploadError::Forbidden);
        }
        Ok(())
    }
}

pub(crate) async fn lock_cache_workspace(
    tx: &mut UploadTransaction,
    repo_id: i64,
) -> Result<(CacheWorkspace, i64), CiCacheUploadError> {
    let workspace: CacheWorkspace = storage_query!(
        tx,
        sqlx::query_as(
            "SELECT workspace_id AS id, CASE WHEN kind = 'organization' THEN owner_id END AS org_id
             FROM repository_workspaces WHERE repo_id = $1"
        )
        .bind(repo_id),
        fetch_optional
    )?
    .ok_or(CiCacheUploadError::Forbidden)?;
    let quota = if let Some(org_id) = workspace.org_id {
        let lock_org = tx.locking_sql(
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL",
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL FOR UPDATE",
        );
        storage_query!(
            tx,
            sqlx::query_scalar(lock_org).bind(org_id),
            fetch_optional
        )?
        .ok_or(CiCacheUploadError::Forbidden)?
    } else {
        0
    };
    Ok((workspace, quota))
}

impl CacheWorkspace {
    pub(crate) async fn check_growth(
        &self,
        tx: &mut UploadTransaction,
        quota: i64,
        growth: i64,
    ) -> Result<(), CiCacheUploadError> {
        if let Some(org_id) = self.org_id
            && quota > 0
            && growth > 0
            && !tx
                .organization_storage_fits(&self.id, org_id, quota, growth.into())
                .await?
        {
            return Err(CiCacheUploadError::QuotaExceeded);
        }
        Ok(())
    }
}

pub(crate) async fn reserve_cache_blob(
    tx: &mut UploadTransaction,
    upload: &CiCacheUpload,
    workspace: CacheWorkspace,
    quota: i64,
    growth: i64,
    blob: PendingCacheBlob,
) -> Result<CacheStaging, CiCacheUploadError> {
    let at = Timestamp::now().as_millisecond();
    if blob.repo_id != upload.repo_id || blob.location != upload.location || at >= blob.expires_at {
        return Err(CiCacheUploadError::InvalidLease);
    }
    workspace.check_growth(tx, quota, growth).await?;
    let reservation_id = if let Some(org_id) = workspace.org_id {
        let mut entropy = [0_u8; 16];
        getrandom::fill(&mut entropy).map_err(|error| {
            CiCacheUploadError::Unavailable(anyhow::anyhow!(
                "generate cache reservation ID: {error}"
            ))
        })?;
        let id = hex::encode(entropy);
        storage_query!(
            tx,
            sqlx::query(
                "DELETE FROM storage_upload_reservations WHERE org_id = $1 AND expires_at <= $2"
            )
            .bind(org_id)
            .bind(at),
            execute
        )?;
        storage_query!(
            tx,
            sqlx::query("INSERT INTO storage_upload_reservations (id, repo_id, org_id, size_bytes, expires_at)
                VALUES ($1, $2, $3, $4, $5)")
                .bind(&id)
                .bind(upload.repo_id)
                .bind(org_id)
                .bind(growth)
                .bind(blob.expires_at),
            execute
        )?;
        Some(id)
    } else {
        None
    };

    Ok(CacheStaging {
        blob,
        workspace,
        reservation_id,
    })
}

pub(crate) async fn consume_cache_blob(
    tx: &mut UploadTransaction,
    upload: &CiCacheUpload,
    staging: &CacheStaging,
    workspace: &CacheWorkspace,
) -> Result<(), CiCacheUploadError> {
    let at = Timestamp::now().as_millisecond();
    if workspace != &staging.workspace || at >= staging.blob.expires_at {
        return Err(CiCacheUploadError::InvalidLease);
    }
    if let Some(id) = &staging.reservation_id {
        let reserved: Option<String> = storage_query!(
            tx,
            sqlx::query_scalar(
                "DELETE FROM storage_upload_reservations
                WHERE id = $1 AND repo_id = $2 AND org_id = $3 AND expires_at > $4 RETURNING id"
            )
            .bind(id)
            .bind(upload.repo_id)
            .bind(workspace.org_id)
            .bind(at),
            fetch_optional
        )?;
        if reserved.is_none() {
            return Err(CiCacheUploadError::InvalidLease);
        }
    }
    let staged: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(
            "DELETE FROM ci_cache_blob_deletions
             WHERE blob_path = $1 AND repo_id = $2 AND retry_at = $3 RETURNING repo_id"
        )
        .bind(&upload.location)
        .bind(upload.repo_id)
        .bind(staging.blob.cleanup_at),
        fetch_optional
    )?;
    if staged.is_none() {
        return Err(CiCacheUploadError::InvalidLease);
    }
    Ok(())
}

impl Store {
    /// Record the unique key before creating a local file or sending bytes to
    /// shared storage. Recovery can collect the exact object after a crash.
    pub async fn register_cache_blob(
        &self,
        repo_id: i64,
        location: String,
    ) -> Result<PendingCacheBlob, CiCacheUploadError> {
        if ci_cache_blob_key(repo_id, &location).is_none() {
            return Err(CiCacheUploadError::Forbidden);
        }
        let at = Timestamp::now();
        let blob = PendingCacheBlob {
            repo_id,
            location,
            expires_at: (at + RESERVATION_TTL).as_millisecond(),
            cleanup_at: (at + STAGE_TTL).as_millisecond(),
        };
        let mut tx = self
            .begin_storage_transaction()
            .await
            .map_err(|error| CiCacheUploadError::Unavailable(error.into()))?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO ci_cache_blob_deletions (blob_path, repo_id, retry_at)
                VALUES ($1, $2, $3)"
            )
            .bind(&blob.location)
            .bind(blob.repo_id)
            .bind(blob.cleanup_at),
            execute
        )?;
        tx.commit().await?;
        Ok(blob)
    }

    pub(crate) async fn cancel_cache_staging(&self, staging: &CacheStaging) {
        let Some(id) = &staging.reservation_id else {
            return;
        };
        let sql = "DELETE FROM storage_upload_reservations WHERE id = $1";
        let _ = match &self.pool {
            crate::Pool::Sqlite(pool) => sqlx::query(sql).bind(id).execute(pool).await.map(|_| ()),
            crate::Pool::Postgres(pool) => {
                sqlx::query(sql).bind(id).execute(pool).await.map(|_| ())
            }
        };
        // Keep the deferred deletion record in case publication was interrupted
        // or the outcome of the database commit was uncertain.
    }
}

pub fn ci_cache_blob_key(repo_id: i64, location: &str) -> Option<&str> {
    let key = location.strip_prefix("s3:").unwrap_or(location);
    let name = key.strip_prefix(&format!("ci-cache/{repo_id}/"))?;
    (repo_id > 0 && !name.contains(['/', '\\', '\0', '\r', '\n']) && name.ends_with(".blob"))
        .then_some(key)
}
