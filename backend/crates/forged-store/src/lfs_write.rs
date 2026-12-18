use crate::{Access, Pool, Store, catalog};
use anyhow::Context;
use jiff::{SignedDuration, Timestamp};
use sqlx::{Postgres, Sqlite, Transaction};
use std::fmt;

const RESERVATION_TTL: SignedDuration = SignedDuration::from_mins(30);
pub(crate) const MAINTENANCE_MESSAGE: &str =
    "SELECT maintenance_msg FROM site_settings WHERE id = 1 AND maintenance <> 0";

pub enum LfsUploadMode<'a> {
    Replace,
    Create(&'a str),
    Verify(&'a str),
}

#[derive(Debug)]
pub enum LfsUploadError {
    NotFound,
    Forbidden,
    Archived,
    Maintenance(String),
    QuotaExceeded,
    ReservationExpired,
    BackendChanged,
    InvalidObject,
    ReadOnly,
    Database(sqlx::Error),
    ReservationId(getrandom::Error),
}

impl fmt::Display for LfsUploadError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotFound => output.write_str("repository not found"),
            Self::Forbidden => output.write_str("repository write access required"),
            Self::Archived => output.write_str("repo is archived"),
            Self::Maintenance(message) => output.write_str(message),
            Self::QuotaExceeded => output.write_str("storage quota exceeded"),
            Self::ReservationExpired => {
                output.write_str("upload reservation expired; retry the upload")
            }
            Self::BackendChanged => output.write_str("LFS object has moved to shared storage"),
            Self::InvalidObject => output.write_str("invalid LFS object identity or size"),
            Self::ReadOnly => output.write_str("database was opened for inspection"),
            Self::Database(error) => {
                write!(output, "LFS upload database operation failed: {error}")
            }
            Self::ReservationId(error) => {
                write!(output, "generate LFS upload reservation ID: {error}")
            }
        }
    }
}

impl std::error::Error for LfsUploadError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Database(error) => Some(error),
            _ => None,
        }
    }
}

impl From<sqlx::Error> for LfsUploadError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

pub struct LfsUploadReservation {
    repository_id: i64,
    writer_id: i64,
    repository: UploadRepository,
    oid: String,
    size: i64,
    id: Option<String>,
    expires_at: i64,
}

impl LfsUploadReservation {
    pub fn remaining(&self) -> std::time::Duration {
        let remaining = self
            .expires_at
            .saturating_sub(Timestamp::now().as_millisecond());
        std::time::Duration::from_millis(u64::try_from(remaining).unwrap_or_default())
    }
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
struct UploadRepository {
    owner_id: i64,
    org_id: Option<i64>,
    workspace_id: String,
    root_org_id: Option<i64>,
    archived: bool,
}

pub(crate) enum UploadTransaction {
    Sqlite(Transaction<'static, Sqlite>),
    Postgres(Transaction<'static, Postgres>),
}

// SQLx has separate query types for the two drivers. Keep the SQL and the
// transaction logic shared while targeting each concrete connection.
macro_rules! query {
    ($tx:expr, $query:expr, execute) => {
        match $tx {
            UploadTransaction::Sqlite(tx) => ($query).execute(&mut **tx).await.map(|_| ()),
            UploadTransaction::Postgres(tx) => ($query).execute(&mut **tx).await.map(|_| ()),
        }
    };
    ($tx:expr, $query:expr, $fetch:ident) => {
        match $tx {
            UploadTransaction::Sqlite(tx) => ($query).$fetch(&mut **tx).await,
            UploadTransaction::Postgres(tx) => ($query).$fetch(&mut **tx).await,
        }
    };
}

pub(crate) use query as storage_query;

impl Store {
    pub async fn expire_storage_reservations(&self, at: Timestamp) -> anyhow::Result<()> {
        self.require_write_access()?;
        let sql = "DELETE FROM storage_upload_reservations WHERE expires_at <= $1";
        let cutoff = at.as_millisecond();
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query(sql)
                .bind(cutoff)
                .execute(pool)
                .await
                .map(|_| ()),
            Pool::Postgres(pool) => sqlx::query(sql)
                .bind(cutoff)
                .execute(pool)
                .await
                .map(|_| ()),
        }
        .context("expire storage reservations")
    }

    pub async fn storage_maintenance_message(&self) -> anyhow::Result<Option<String>> {
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(MAINTENANCE_MESSAGE)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(MAINTENANCE_MESSAGE)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read site maintenance settings")
    }

    /// Reserves the verified size before an LFS upload publishes its bytes.
    pub async fn reserve_lfs_upload(
        &self,
        repository_id: i64,
        writer_id: i64,
        oid: &str,
        size: i64,
        mode: LfsUploadMode<'_>,
    ) -> Result<Option<LfsUploadReservation>, LfsUploadError> {
        if repository_id <= 0
            || size < 0
            || oid.len() != 64
            || !oid
                .bytes()
                .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
        {
            return Err(LfsUploadError::InvalidObject);
        }

        let mut tx = self.begin_storage_transaction().await?;
        let (repository, quota) = tx.authorize_upload(repository_id, writer_id).await?;
        let previous = tx.lfs_metadata(repository_id, oid).await?;
        if let LfsUploadMode::Create(location) | LfsUploadMode::Verify(location) = mode {
            if previous
                .as_ref()
                .is_some_and(|object| object.size == size && object.location == location)
            {
                tx.commit().await?;
                return Ok(None);
            }
            if matches!(mode, LfsUploadMode::Verify(_)) {
                return Err(LfsUploadError::BackendChanged);
            }
        }
        let now = Timestamp::now();
        let expires_at = (now + RESERVATION_TTL).as_millisecond();
        let id = if let Some(org_id) = repository.root_org_id {
            let growth = size
                .saturating_sub(previous.map_or(0, |object| object.size))
                .max(0);
            if quota > 0
                && growth > 0
                && !tx
                    .organization_storage_fits(
                        &repository.workspace_id,
                        org_id,
                        quota,
                        growth.into(),
                    )
                    .await?
            {
                return Err(LfsUploadError::QuotaExceeded);
            }
            let mut random = [0; 16];
            getrandom::fill(&mut random).map_err(LfsUploadError::ReservationId)?;
            let id = hex::encode(random);
            // Expired rows are ignored in accounting and no longer block a
            // transfer; reap them here before inserting a new reservation.
            query!(
                &mut tx,
                sqlx::query(
                    "DELETE FROM storage_upload_reservations WHERE org_id = $1 AND expires_at <= $2"
                )
                .bind(org_id)
                .bind(now.as_millisecond()),
                execute
            )?;
            query!(
                &mut tx,
                sqlx::query("INSERT INTO storage_upload_reservations (id, repo_id, org_id, size_bytes, expires_at)
                            VALUES ($1, $2, $3, $4, $5)")
                    .bind(&id)
                    .bind(repository_id)
                    .bind(org_id)
                    .bind(growth)
                    .bind(expires_at),
                execute
            )?;
            Some(id)
        } else {
            None
        };
        tx.commit().await?;
        Ok(Some(LfsUploadReservation {
            repository_id,
            writer_id,
            repository,
            oid: oid.to_owned(),
            size,
            id,
            expires_at,
        }))
    }

    /// Records published bytes and consumes the reservation in one transaction.
    pub async fn finalize_lfs_upload(
        &self,
        reservation: &LfsUploadReservation,
        storage_location: &str,
    ) -> Result<(), LfsUploadError> {
        let key = crate::lfs_object_key(reservation.repository_id, &reservation.oid)
            .ok_or(LfsUploadError::InvalidObject)?;
        let location_key = storage_location
            .strip_prefix("s3:")
            .unwrap_or(storage_location);
        if key != location_key {
            return Err(LfsUploadError::InvalidObject);
        }
        let mut tx = self.begin_storage_transaction().await?;
        let (repository, _) = tx
            .authorize_upload(reservation.repository_id, reservation.writer_id)
            .await?;
        let now = Timestamp::now().as_millisecond();
        if repository != reservation.repository || now >= reservation.expires_at {
            return Err(LfsUploadError::ReservationExpired);
        }
        if let Some(id) = &reservation.id {
            let previous = tx
                .lfs_metadata(reservation.repository_id, &reservation.oid)
                .await?;
            let growth = reservation
                .size
                .saturating_sub(previous.map_or(0, |object| object.size));
            let reserved_size: Option<i64> = query!(
                &mut tx,
                sqlx::query_scalar(
                    "DELETE FROM storage_upload_reservations
                            WHERE id = $1 AND repo_id = $2 AND org_id = $3 AND expires_at > $4
                            RETURNING size_bytes"
                )
                .bind(id)
                .bind(reservation.repository_id)
                .bind(repository.root_org_id)
                .bind(now),
                fetch_optional
            )?;
            if reserved_size.is_none_or(|size| size < growth) {
                return Err(LfsUploadError::ReservationExpired);
            }
        }

        let timestamp = catalog::now();
        let updated: Option<i64> = query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO lfs_objects (repo_id, oid, size, blob_path, created_at, last_used_at)
                 VALUES ($1, $2, $3, $4, $5, '')
                 ON CONFLICT (repo_id, oid) DO UPDATE SET
                     size = excluded.size,
                     blob_path = excluded.blob_path
                 WHERE substr(lfs_objects.blob_path, 1, 3) <> 's3:'
                    OR substr(excluded.blob_path, 1, 3) = 's3:'
                 RETURNING id"
            )
            .bind(reservation.repository_id)
            .bind(&reservation.oid)
            .bind(reservation.size)
            .bind(storage_location)
            .bind(&timestamp),
            fetch_optional
        )?;
        if updated.is_none() {
            return Err(LfsUploadError::BackendChanged);
        }
        tx.commit().await?;
        Ok(())
    }

    pub async fn cancel_lfs_upload(
        &self,
        reservation: &LfsUploadReservation,
    ) -> anyhow::Result<()> {
        let Some(id) = &reservation.id else {
            return Ok(());
        };
        self.require_write_access()?;
        let sql = "DELETE FROM storage_upload_reservations WHERE id = $1";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query(sql).bind(id).execute(pool).await.map(|_| ()),
            Pool::Postgres(pool) => sqlx::query(sql).bind(id).execute(pool).await.map(|_| ()),
        }
        .context("cancel LFS upload reservation")
    }

    pub async fn touch_lfs_downloads(&self, ids: &[i64]) -> anyhow::Result<()> {
        self.require_write_access()?;
        if ids.is_empty() {
            return Ok(());
        }
        let (requested, input) = self.requested_values("$2", ids)?;
        let sql = format!(
            "UPDATE lfs_objects SET last_used_at = $1
            WHERE id IN (SELECT CAST(value AS BIGINT) FROM {requested}) AND last_used_at < $1"
        );
        let timestamp = catalog::now();
        macro_rules! touch {
            ($pool:expr) => {
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .bind(timestamp)
                    .bind(input)
                    .execute($pool)
                    .await
                    .map(|_| ())
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => touch!(pool),
            Pool::Postgres(pool) => touch!(pool),
        }
        .context("touch downloaded LFS objects")
    }

    pub(crate) async fn begin_storage_transaction(
        &self,
    ) -> Result<UploadTransaction, LfsUploadError> {
        self.begin_write_transaction(false).await
    }

    pub(crate) async fn begin_authorization_snapshot(
        &self,
    ) -> Result<UploadTransaction, LfsUploadError> {
        self.begin_write_transaction(true).await
    }

    async fn begin_write_transaction(
        &self,
        snapshot: bool,
    ) -> Result<UploadTransaction, LfsUploadError> {
        if self.access != Access::ReadWrite {
            return Err(LfsUploadError::ReadOnly);
        }
        Ok(match &self.pool {
            Pool::Sqlite(pool) => {
                UploadTransaction::Sqlite(pool.begin_with("BEGIN IMMEDIATE").await?)
            }
            Pool::Postgres(pool) => {
                let statement = if snapshot {
                    // Read and lock the same ACL version throughout a merge.
                    "BEGIN ISOLATION LEVEL REPEATABLE READ; SELECT id FROM site_settings WHERE id = 1 FOR SHARE"
                } else {
                    // Quota accounting must see the preceding lock holder's changes.
                    "BEGIN ISOLATION LEVEL READ COMMITTED; SELECT id FROM site_settings WHERE id = 1 FOR SHARE"
                };
                UploadTransaction::Postgres(pool.begin_with(statement).await?)
            }
        })
    }
}

impl UploadTransaction {
    pub(crate) async fn commit(self) -> Result<(), sqlx::Error> {
        match self {
            Self::Sqlite(tx) => tx.commit().await,
            Self::Postgres(tx) => tx.commit().await,
        }
    }

    async fn authorize_upload(
        &mut self,
        repository_id: i64,
        writer_id: i64,
    ) -> Result<(UploadRepository, i64), LfsUploadError> {
        if let Self::Postgres(tx) = self {
            let locked: Option<i64> =
                sqlx::query_scalar("SELECT id FROM repos WHERE id = $1 FOR UPDATE")
                    .bind(repository_id)
                    .fetch_optional(&mut **tx)
                    .await?;
            if locked.is_none() {
                return Err(LfsUploadError::NotFound);
            }
        }
        let repository: UploadRepository = query!(
            self,
            sqlx::query_as(
                "SELECT r.owner_id, r.org_id, w.workspace_id,
                               CASE WHEN w.kind = 'organization' THEN w.owner_id END AS root_org_id,
                               r.is_archived <> 0 AS archived
                            FROM repos r JOIN repository_workspaces w ON w.repo_id = r.id
                            WHERE r.id = $1 AND r.deleted_at = ''"
            )
            .bind(repository_id),
            fetch_optional
        )?
        .ok_or(LfsUploadError::NotFound)?;
        if repository.archived {
            return Err(LfsUploadError::Archived);
        }

        // Lock the repository row before its root organization row.
        let quota = if let Some(org_id) = repository.root_org_id {
            let sql = self.locking_sql(
                "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL",
                "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL FOR UPDATE",
            );
            query!(self, sqlx::query_scalar(sql).bind(org_id), fetch_one)?
        } else {
            0
        };
        let sql = self.locking_sql(
            "SELECT is_admin <> 0 FROM users WHERE id = $1 AND id > 0 AND deleted_at = '' AND retired_at = ''",
            "SELECT is_admin <> 0 FROM users WHERE id = $1 AND id > 0 AND deleted_at = '' AND retired_at = '' FOR SHARE",
        );
        let is_admin: bool = query!(
            self,
            sqlx::query_scalar(sql).bind(writer_id),
            fetch_optional
        )?
        .ok_or(LfsUploadError::Forbidden)?;
        if !is_admin {
            let maintenance: Option<String> = query!(
                self,
                sqlx::query_scalar(MAINTENANCE_MESSAGE),
                fetch_optional
            )?;
            if let Some(message) = maintenance {
                return Err(LfsUploadError::Maintenance(message));
            }
        }
        if is_admin || (repository.org_id.is_none() && repository.owner_id == writer_id) {
            return Ok((repository, quota));
        }
        if let Some(org_id) = repository.org_id {
            let sql = self.locking_sql(
                "SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2",
                "SELECT role FROM org_members WHERE org_id = $1 AND user_id = $2 FOR SHARE",
            );
            let role: Option<String> = query!(
                self,
                sqlx::query_scalar(sql).bind(org_id).bind(writer_id),
                fetch_optional
            )?;
            if matches!(role.as_deref(), Some("owner" | "admin" | "member")) {
                return Ok((repository, quota));
            }
        }
        let sql = self.locking_sql(
            "SELECT perm FROM repo_collaborators WHERE repo_id = $1 AND user_id = $2",
            "SELECT perm FROM repo_collaborators WHERE repo_id = $1 AND user_id = $2 FOR SHARE",
        );
        let permission: Option<String> = query!(
            self,
            sqlx::query_scalar(sql).bind(repository_id).bind(writer_id),
            fetch_optional
        )?;
        if matches!(permission.as_deref(), Some("write" | "admin")) {
            Ok((repository, quota))
        } else {
            Err(LfsUploadError::Forbidden)
        }
    }

    pub(crate) fn locking_sql(&self, sqlite: &'static str, postgres: &'static str) -> &'static str {
        match self {
            Self::Sqlite(_) => sqlite,
            Self::Postgres(_) => postgres,
        }
    }

    async fn lfs_metadata(
        &mut self,
        repository_id: i64,
        oid: &str,
    ) -> Result<Option<crate::LfsObject>, sqlx::Error> {
        query!(
            self,
            sqlx::query_as(crate::lfs_read::OBJECT_SQL)
                .bind(repository_id)
                .bind(oid),
            fetch_optional
        )
    }
}
