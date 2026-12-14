use anyhow::{Context, Result, anyhow};
use jiff::{SignedDuration, Timestamp};

use crate::{
    AccountCredential, Identity, Pool, ReadableRepository, ReleaseMutationError, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    object_migration::release_asset_keys,
};

const RESERVATION_TTL: SignedDuration = SignedDuration::from_mins(30);
const PUBLICATION_GRACE: SignedDuration = SignedDuration::from_mins(5);
const CLEANUP_LEASE: SignedDuration = SignedDuration::from_mins(2);

#[derive(sqlx::FromRow)]
pub struct ReleaseAsset {
    pub id: i64,
    pub name: String,
    pub size: i64,
    pub content_type: String,
    pub download_count: i64,
    pub created_at: String,
}

pub struct NewReleaseAsset<'a> {
    pub release_id: i64,
    pub tag: &'a str,
    pub name: &'a str,
    pub content_type: &'a str,
    pub size: i64,
    pub remote: bool,
}

#[derive(Debug)]
pub enum ReleaseAssetUploadError {
    Rejected(ReleaseMutationError),
    InvalidAsset,
    QuotaExceeded,
    Expired,
    Database(anyhow::Error),
    CommitUncertain(sqlx::Error),
}

impl From<ReleaseMutationError> for ReleaseAssetUploadError {
    fn from(error: ReleaseMutationError) -> Self {
        Self::Rejected(error)
    }
}

impl From<sqlx::Error> for ReleaseAssetUploadError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

#[derive(PartialEq, Eq, sqlx::FromRow)]
struct ReleaseAssetScope {
    workspace_id: String,
    org_id: Option<i64>,
}

pub struct ReleaseAssetReservation {
    repository_id: i64,
    actor_id: i64,
    release_id: i64,
    tag: String,
    name: String,
    content_type: String,
    size: i64,
    scope: ReleaseAssetScope,
    quota_id: String,
    deletion_id: i64,
    location: String,
    expires_at: i64,
    cleanup_after: i64,
}

impl ReleaseAssetReservation {
    pub fn key(&self) -> &str {
        self.location.strip_prefix("s3:").unwrap_or(&self.location)
    }

    pub fn expires_at(&self) -> i64 {
        self.expires_at
    }

    pub fn remaining(&self) -> std::time::Duration {
        let millis = self
            .expires_at
            .saturating_sub(Timestamp::now().as_millisecond());
        std::time::Duration::from_millis(u64::try_from(millis).unwrap_or_default())
    }
}

pub enum ReleaseAssetAbandon {
    Collision,
    PublicationFinished,
    PublicationUncertain,
}

#[derive(sqlx::FromRow)]
pub struct ReleaseAssetDeletion {
    pub id: i64,
    release_id: i64,
    storage_path: String,
    retry_at: i64,
}

impl ReleaseAssetDeletion {
    /// Local paths are resolved from the release ID and basename; remote
    /// references must match their complete release-scoped key.
    pub fn object(&self) -> Option<(bool, String)> {
        let (local, remote) = release_asset_keys(self.release_id, &self.storage_path)?;
        match self.storage_path.strip_prefix("s3:") {
            Some(key) if key == remote => Some((true, remote)),
            Some(_) => None,
            None => Some((false, local)),
        }
    }
}

pub fn valid_release_asset_name(name: &str) -> bool {
    !name.is_empty() && !name.contains(['/', '\\', '\0', '\r', '\n'])
}

impl Store {
    pub async fn list_release_assets(&self, release_id: i64) -> Result<Vec<ReleaseAsset>> {
        let sql = "SELECT id, name, size_bytes AS size, content_type, download_count, created_at
                   FROM release_assets WHERE release_id = $1 ORDER BY name, id";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(sql).bind(release_id).fetch_all(pool).await,
            Pool::Postgres(pool) => sqlx::query_as(sql).bind(release_id).fetch_all(pool).await,
        }
        .context("list release assets")
    }

    pub async fn reserve_release_asset(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        asset: NewReleaseAsset<'_>,
    ) -> Result<ReleaseAssetReservation, ReleaseAssetUploadError> {
        if !valid_release_asset_name(asset.name) || asset.size < 0 {
            return Err(ReleaseAssetUploadError::InvalidAsset);
        }
        let mut tx = self
            .begin_release_write(repository, actor, credential, asset.tag, false)
            .await?;
        let scope = tx
            .release_asset_scope(repository.id, asset.release_id, asset.tag)
            .await?;
        let quota = tx.lock_release_asset_quota(&scope).await?;
        tx.check_release_asset_quota(&scope, quota, asset.size)
            .await?;

        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(|error| {
            ReleaseAssetUploadError::Database(anyhow!("generate release asset key: {error}"))
        })?;
        let quota_id = hex::encode(random);
        let (local, shared) = release_asset_keys(asset.release_id, &format!("asset-{quota_id}"))
            .ok_or(ReleaseAssetUploadError::InvalidAsset)?;
        let location = if asset.remote {
            format!("s3:{shared}")
        } else {
            local
        };
        let at = Timestamp::now();
        let expires_at = (at + RESERVATION_TTL).as_millisecond();
        let cleanup_after = (at + RESERVATION_TTL + PUBLICATION_GRACE).as_millisecond();
        if let Some(org) = scope.org_id {
            storage_query!(
                &mut tx,
                sqlx::query(
                    "DELETE FROM storage_upload_reservations WHERE org_id = $1 AND expires_at <= $2"
                )
                .bind(org)
                .bind(at.as_millisecond()),
                execute
            )?;
            storage_query!(
                &mut tx,
                sqlx::query("INSERT INTO storage_upload_reservations (id, repo_id, org_id, size_bytes, expires_at)
                             VALUES ($1, $2, $3, $4, $5)")
                    .bind(&quota_id)
                    .bind(repository.id)
                    .bind(org)
                    .bind(asset.size)
                    .bind(expires_at),
                execute
            )?;
        }
        // Put the generated key on the existing deletion queue before
        // publishing. The delay lets pending storage operations settle.
        let deletion_id = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO release_asset_deletions (release_id, storage_path, retry_at)
                                VALUES ($1, $2, $3) RETURNING id"
            )
            .bind(asset.release_id)
            .bind(&location)
            .bind(cleanup_after),
            fetch_one
        )?;
        tx.commit().await?;
        Ok(ReleaseAssetReservation {
            repository_id: repository.id,
            actor_id: actor.id,
            release_id: asset.release_id,
            tag: asset.tag.to_owned(),
            name: asset.name.to_owned(),
            content_type: asset.content_type.to_owned(),
            size: asset.size,
            scope,
            quota_id,
            deletion_id,
            location,
            expires_at,
            cleanup_after,
        })
    }

    pub async fn finalize_release_asset(
        &self,
        repository: &ReadableRepository,
        actor: &Identity,
        credential: AccountCredential<'_>,
        reservation: &ReleaseAssetReservation,
    ) -> Result<i64, ReleaseAssetUploadError> {
        if repository.id != reservation.repository_id || actor.id != reservation.actor_id {
            return Err(ReleaseAssetUploadError::Expired);
        }
        let mut tx = self
            .begin_release_write(repository, actor, credential, &reservation.tag, false)
            .await?;
        let scope = tx
            .release_asset_scope(repository.id, reservation.release_id, &reservation.tag)
            .await?;
        if scope != reservation.scope {
            return Err(ReleaseAssetUploadError::Expired);
        }
        let quota = tx.lock_release_asset_quota(&scope).await?;
        let at = Timestamp::now().as_millisecond();
        if reservation.expires_at <= at {
            return Err(ReleaseAssetUploadError::Expired);
        }
        if let Some(org) = scope.org_id {
            let size: Option<i64> = storage_query!(
                &mut tx,
                sqlx::query_scalar("DELETE FROM storage_upload_reservations
                    WHERE id = $1 AND repo_id = $2 AND org_id = $3 AND expires_at > $4 RETURNING size_bytes")
                    .bind(&reservation.quota_id)
                    .bind(repository.id)
                    .bind(org)
                    .bind(at),
                fetch_optional
            )?;
            if size != Some(reservation.size) {
                return Err(ReleaseAssetUploadError::Expired);
            }
            tx.check_release_asset_quota(&scope, quota, reservation.size)
                .await?;
        }
        let pending: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "DELETE FROM release_asset_deletions
                 WHERE id = $1 AND storage_path = $2 AND retry_at = $3 RETURNING id"
            )
            .bind(reservation.deletion_id)
            .bind(&reservation.location)
            .bind(reservation.cleanup_after),
            fetch_optional
        )?;
        if pending.is_none() || reservation.expires_at <= Timestamp::now().as_millisecond() {
            return Err(ReleaseAssetUploadError::Expired);
        }
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO release_assets
                (release_id, name, size_bytes, content_type, storage_path, created_at)
                VALUES ($1, $2, $3, $4, $5, $6) RETURNING id"
            )
            .bind(reservation.release_id)
            .bind(&reservation.name)
            .bind(reservation.size)
            .bind(&reservation.content_type)
            .bind(&reservation.location)
            .bind(now()),
            fetch_one
        )?;
        tx.commit()
            .await
            .map_err(ReleaseAssetUploadError::CommitUncertain)?;
        Ok(id)
    }

    pub async fn recover_release_asset(
        &self,
        reservation: &ReleaseAssetReservation,
    ) -> Result<Option<i64>> {
        let mut tx = self.begin_storage_transaction().await?;
        // Wait for the transaction whose COMMIT acknowledgement was lost.
        if let UploadTransaction::Postgres(tx) = &mut tx {
            sqlx::query("SELECT id FROM repos WHERE id = $1 FOR NO KEY UPDATE")
                .bind(reservation.repository_id)
                .execute(&mut **tx)
                .await?;
        }
        storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT id FROM release_assets WHERE release_id = $1 AND storage_path = $2"
            )
            .bind(reservation.release_id)
            .bind(&reservation.location),
            fetch_optional
        )
        .context("resolve release asset commit")
    }

    pub async fn abandon_release_asset(
        &self,
        reservation: &ReleaseAssetReservation,
        outcome: ReleaseAssetAbandon,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        if reservation.scope.org_id.is_some() {
            storage_query!(
                &mut tx,
                sqlx::query(
                    "DELETE FROM storage_upload_reservations WHERE id = $1 AND repo_id = $2"
                )
                .bind(&reservation.quota_id)
                .bind(reservation.repository_id),
                execute
            )?;
        }
        match outcome {
            ReleaseAssetAbandon::Collision => storage_query!(
                &mut tx,
                sqlx::query("DELETE FROM release_asset_deletions WHERE id = $1 AND retry_at = $2")
                    .bind(reservation.deletion_id)
                    .bind(reservation.cleanup_after),
                execute
            )?,
            ReleaseAssetAbandon::PublicationFinished => storage_query!(
                &mut tx,
                sqlx::query("UPDATE release_asset_deletions SET retry_at = $3 WHERE id = $1 AND retry_at = $2")
                    .bind(reservation.deletion_id)
                    .bind(reservation.cleanup_after)
                    .bind(Timestamp::now().as_millisecond()),
                execute
            )?,
            ReleaseAssetAbandon::PublicationUncertain => (),
        }
        tx.commit().await.context("abandon release asset upload")
    }

    pub async fn claim_release_asset_deletions(
        &self,
        at: Timestamp,
    ) -> Result<Vec<ReleaseAssetDeletion>> {
        self.require_write_access()?;
        let lock = match &self.pool {
            Pool::Sqlite(_) => "",
            Pool::Postgres(_) => " FOR UPDATE SKIP LOCKED",
        };
        let sql = format!(
            "UPDATE release_asset_deletions SET retry_at = $2
             WHERE id IN (SELECT id FROM release_asset_deletions WHERE retry_at <= $1
                          ORDER BY id LIMIT 32{lock}) AND retry_at <= $1
             RETURNING id, release_id, storage_path, retry_at"
        );
        macro_rules! claim {
            ($pool:expr) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(at.as_millisecond())
                    .bind((at + CLEANUP_LEASE).as_millisecond())
                    .fetch_all($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => claim!(pool),
            Pool::Postgres(pool) => claim!(pool),
        }
        .context("claim release asset deletions")
    }

    pub async fn release_asset_still_referenced(
        &self,
        deletion: &ReleaseAssetDeletion,
    ) -> Result<bool> {
        let (remote, key) = deletion
            .object()
            .context("invalid release asset location")?;
        let name = key
            .rsplit('/')
            .next()
            .context("invalid release asset basename")?;
        // Compare local paths by the same basename rule used for downloads.
        let sql = "SELECT EXISTS (
            SELECT 1 FROM release_assets WHERE release_id = $1 AND
             (storage_path = $2 OR (NOT $4 AND substr(storage_path, 1, 3) <> 's3:' AND
              (rtrim(storage_path, '/') = $3 OR
               substr(rtrim(storage_path, '/'), length(rtrim(storage_path, '/')) - length($3)) = '/' || $3)))
        )";
        macro_rules! referenced {
            ($pool:expr) => {
                sqlx::query_scalar(sql)
                    .bind(deletion.release_id)
                    .bind(&deletion.storage_path)
                    .bind(name)
                    .bind(remote)
                    .fetch_one($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => referenced!(pool),
            Pool::Postgres(pool) => referenced!(pool),
        }
        .context("check release asset references")
    }

    pub async fn finish_release_asset_deletion(
        &self,
        deletion: &ReleaseAssetDeletion,
        retry_at: Option<Timestamp>,
    ) -> Result<()> {
        self.require_write_access()?;
        macro_rules! finish {
            ($pool:expr) => {
                if let Some(retry_at) = retry_at {
                    sqlx::query("UPDATE release_asset_deletions SET retry_at = $3 WHERE id = $1 AND retry_at = $2")
                        .bind(deletion.id)
                        .bind(deletion.retry_at)
                        .bind(retry_at.as_millisecond())
                        .execute($pool)
                        .await
                        .map(|_| ())
                } else {
                    sqlx::query("DELETE FROM release_asset_deletions WHERE id = $1 AND retry_at = $2")
                        .bind(deletion.id)
                        .bind(deletion.retry_at)
                        .execute($pool)
                        .await
                        .map(|_| ())
                }
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => finish!(pool),
            Pool::Postgres(pool) => finish!(pool),
        }
        .context("finish release asset deletion")
    }
}

impl UploadTransaction {
    async fn release_asset_scope(
        &mut self,
        repository_id: i64,
        release_id: i64,
        tag: &str,
    ) -> Result<ReleaseAssetScope, ReleaseAssetUploadError> {
        let lock = self.locking_sql("", " FOR KEY SHARE OF v");
        let sql = format!(
            "SELECT w.workspace_id, CASE WHEN w.kind = 'organization' THEN w.owner_id END AS org_id
             FROM releases v JOIN repository_workspaces w ON w.repo_id = v.repo_id
             WHERE v.id = $1 AND v.repo_id = $2 AND v.tag = $3{lock}"
        );
        storage_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(release_id)
                .bind(repository_id)
                .bind(tag),
            fetch_optional
        )?
        .ok_or_else(|| ReleaseMutationError::NotFound.into())
    }

    async fn lock_release_asset_quota(
        &mut self,
        scope: &ReleaseAssetScope,
    ) -> Result<i64, sqlx::Error> {
        let Some(org) = scope.org_id else {
            return Ok(0);
        };
        let sql = self.locking_sql(
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL",
            "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL FOR UPDATE",
        );
        storage_query!(self, sqlx::query_scalar(sql).bind(org), fetch_one)
    }

    async fn check_release_asset_quota(
        &mut self,
        scope: &ReleaseAssetScope,
        quota: i64,
        size: i64,
    ) -> Result<(), ReleaseAssetUploadError> {
        if let Some(org) = scope.org_id
            && quota > 0
            && size > 0
            && !self
                .organization_storage_fits(&scope.workspace_id, org, quota, size.into())
                .await?
        {
            return Err(ReleaseAssetUploadError::QuotaExceeded);
        }
        Ok(())
    }
}
