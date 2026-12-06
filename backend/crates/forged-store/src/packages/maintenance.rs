use anyhow::{Context, Result};
use chrono::{DateTime, Utc};

use super::{Pool, query_packages};
use crate::{
    Store,
    lfs_write::{UploadTransaction, storage_query},
    storage_maintenance::record_result,
};

const UNREFERENCED: &str =
    "NOT EXISTS (SELECT 1 FROM package_versions v WHERE v.digest = package_blobs.digest)
    AND NOT EXISTS (SELECT 1 FROM package_version_blobs b WHERE b.digest = package_blobs.digest)
    AND NOT EXISTS (SELECT 1 FROM package_uploaded_blobs u WHERE u.digest = package_blobs.digest)";

#[derive(sqlx::FromRow)]
pub struct RegistryManifestRoot {
    pub id: i64,
    pub digest: String,
    pub metadata: String,
}

#[derive(sqlx::FromRow)]
pub struct RegistryBlob {
    pub digest: String,
    pub size: i64,
}

fn cutoff(value: DateTime<Utc>) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.9fZ").to_string()
}

impl Store {
    pub async fn expired_registry_uploads(
        &self,
        before: DateTime<Utc>,
        after: &str,
        limit: i64,
    ) -> Result<Vec<String>> {
        let order = match &self.pool {
            Pool::Sqlite(_) => "uuid COLLATE BINARY",
            Pool::Postgres(_) => "uuid COLLATE \"C\"",
        };
        let sql = format!(
            "SELECT uuid FROM package_uploads WHERE started_at <= $1 AND {order} > $2 ORDER BY {order} LIMIT $3"
        );
        let before = cutoff(before);
        query_packages!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(&before)
            .bind(after)
            .bind(limit)
            .fetch_all(pool)
            .await)
        .context("list expired registry uploads")
    }

    pub async fn expire_registry_upload(&self, id: &str, before: DateTime<Utc>) -> Result<bool> {
        self.require_write_access()?;
        let sql = "DELETE FROM package_uploads WHERE uuid = $1 AND started_at <= $2 RETURNING uuid";
        let before = cutoff(before);
        let deleted: Option<String> = query_packages!(self, |pool| sqlx::query_scalar(sql)
            .bind(id)
            .bind(&before)
            .fetch_optional(pool)
            .await)
        .context("expire registry upload")?;
        Ok(deleted.is_some())
    }

    pub async fn has_registry_upload(&self, id: &str) -> Result<bool> {
        query_packages!(self, |pool| sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM package_uploads WHERE uuid = $1)"
        )
        .bind(id)
        .fetch_one(pool)
        .await)
        .context("check registry upload session")
    }

    pub async fn expire_registry_blob_links(&self, before: DateTime<Utc>) -> Result<()> {
        self.require_write_access()?;
        let before = cutoff(before);
        query_packages!(self, |pool| sqlx::query(
            "DELETE FROM package_uploaded_blobs WHERE uploaded_at <= $1"
        )
        .bind(&before)
        .execute(pool)
        .await
        .map(|_| ()))
        .context("expire unattached OCI blob links")
    }

    pub async fn registry_gc_candidates(
        &self,
        before: DateTime<Utc>,
        after: &str,
        limit: i64,
    ) -> Result<Vec<String>> {
        let order = registry_blob_order(&self.pool);
        let sql = format!(
            "SELECT digest FROM package_blobs WHERE created_at < $1 AND {order} > $2
            AND {UNREFERENCED} ORDER BY {order} LIMIT $3"
        );
        let before = cutoff(before);
        query_packages!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(&before)
            .bind(after)
            .bind(limit)
            .fetch_all(pool)
            .await)
        .context("list unreferenced registry blobs")
    }

    /// Keep the shared-volume GC lock exclusive until filesystem and database
    /// removal complete. Package publication takes the same lock in shared mode.
    pub async fn registry_blob_reclaimable(
        &self,
        digest: &str,
        before: DateTime<Utc>,
    ) -> Result<bool> {
        let sql = format!(
            "SELECT EXISTS (SELECT 1 FROM package_blobs WHERE digest = $1 AND created_at < $2 AND {UNREFERENCED})"
        );
        let before = cutoff(before);
        query_packages!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(digest)
            .bind(&before)
            .fetch_one(pool)
            .await)
        .context("recheck unreferenced registry blob")
    }

    pub async fn remove_registry_blob_record(
        &self,
        digest: &str,
        before: DateTime<Utc>,
    ) -> Result<bool> {
        self.require_write_access()?;
        let sql = format!(
            "DELETE FROM package_blobs WHERE digest = $1 AND created_at < $2 AND {UNREFERENCED} RETURNING digest"
        );
        let before = cutoff(before);
        let removed: Option<String> =
            query_packages!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(digest)
                .bind(&before)
                .fetch_optional(pool)
                .await)
            .context("remove unreferenced registry blob record")?;
        Ok(removed.is_some())
    }

    pub async fn registry_manifest_roots(
        &self,
        after: i64,
        limit: i64,
    ) -> Result<Vec<RegistryManifestRoot>> {
        query_packages!(self, |pool| sqlx::query_as(
            "SELECT v.id, v.digest, v.metadata FROM package_versions v JOIN packages p ON p.id = v.package_id
             WHERE p.registry = 'docker' AND v.digest <> '' AND v.id > $1 ORDER BY v.id LIMIT $2"
        ).bind(after).bind(limit).fetch_all(pool).await).context("list OCI manifest roots")
    }

    pub async fn registry_blob_page(&self, after: &str, limit: i64) -> Result<Vec<RegistryBlob>> {
        let order = registry_blob_order(&self.pool);
        let sql = format!(
            "SELECT digest, size FROM package_blobs WHERE {order} > $1 ORDER BY {order} LIMIT $2"
        );
        query_packages!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(after)
            .bind(limit)
            .fetch_all(pool)
            .await)
        .context("list registry blob metadata")
    }

    pub async fn registry_scrub_position(&self) -> Result<String> {
        query_packages!(self, |pool| sqlx::query_scalar(
            "SELECT last_digest FROM registry_scrub_checkpoint WHERE id = 1"
        )
        .fetch_one(pool)
        .await)
        .context("load registry scrub checkpoint")
    }

    pub async fn finish_registry_job(
        &self,
        id: i64,
        ok: bool,
        seen: i64,
        acted: i64,
        notes: &str,
        scrub_position: Option<&str>,
    ) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        record_result(&mut tx, id, ok, seen, acted, notes).await?;
        if let Some(digest) = scrub_position {
            storage_query!(
                &mut tx,
                sqlx::query("UPDATE registry_scrub_checkpoint SET last_digest = $1 WHERE id = 1")
                    .bind(digest),
                execute
            )
            .context("save registry scrub checkpoint")?;
        }
        storage_query!(&mut tx, sqlx::query(
            "DELETE FROM storage_jobs WHERE kind IN ('orphan_gc', 'scrub') AND id NOT IN (
                SELECT id FROM storage_jobs WHERE kind IN ('orphan_gc', 'scrub') ORDER BY id DESC LIMIT 200
             )"
        ), execute).context("trim old registry maintenance outcomes")?;
        tx.commit()
            .await
            .context("commit registry maintenance results")
    }
}

fn registry_blob_order(pool: &Pool) -> &'static str {
    match pool {
        Pool::Sqlite(_) => "digest COLLATE BINARY",
        Pool::Postgres(_) => "digest COLLATE \"C\"",
    }
}
