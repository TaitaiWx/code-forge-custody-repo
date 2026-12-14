use anyhow::Context;
use jiff::{SignedDuration, Timestamp};
use serde::Serialize;

use super::{OrganizationResourceError, OrganizationResourceRead};
use crate::lfs_write::{UploadTransaction, storage_query};

const PACKAGE_UPLOAD_LIFETIME: SignedDuration = SignedDuration::from_hours(24);

#[derive(serde::Deserialize, Serialize, sqlx::FromRow)]
pub struct StorageUsage {
    #[sqlx(default)]
    pub quota_bytes: i64,
    #[sqlx(default)]
    pub used_bytes: i64,
    pub git_bytes: i64,
    pub lfs_bytes: i64,
    pub release_bytes: i64,
    pub artifact_bytes: i64,
    pub cache_bytes: i64,
    pub package_bytes: i64,
    pub reserved_bytes: i64,
}

impl StorageUsage {
    pub(crate) fn used(&self) -> i128 {
        [
            self.git_bytes,
            self.lfs_bytes,
            self.release_bytes,
            self.artifact_bytes,
            self.cache_bytes,
            self.package_bytes,
        ]
        .into_iter()
        .map(i128::from)
        .sum()
    }

    pub(super) fn with_quota(mut self, quota_bytes: i64) -> anyhow::Result<Self> {
        self.quota_bytes = quota_bytes;
        self.used_bytes =
            i64::try_from(self.used()).context("organization storage total overflow")?;
        Ok(self)
    }
}

macro_rules! usage_query {
    ($workspace:expr, $org:expr, $at:expr) => {{
        let at = $at;
        let package_cutoff = (at - PACKAGE_UPLOAD_LIFETIME)
            .strftime("%Y-%m-%dT%H:%M:%S%.9fZ")
            .to_string();
        sqlx::query_as(STORAGE_USAGE)
            .bind($workspace)
            .bind(package_cutoff)
            .bind($org)
            .bind(at.as_millisecond())
    }};
}

impl OrganizationResourceRead {
    pub async fn storage_usage(self) -> Result<StorageUsage, OrganizationResourceError> {
        let mut tx = self.tx;
        let quota: i64 = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT storage_quota_bytes FROM orgs WHERE id = $1 AND parent_id IS NULL"
            )
            .bind(self.org_id),
            fetch_optional
        )
        .context("read organization storage quota")?
        .ok_or(OrganizationResourceError::NotFound)?;
        let workspace = format!("org:{}", self.org_id);
        let usage = tx
            .organization_storage_usage_at(&workspace, self.org_id, Timestamp::now())
            .await
            .context("read organization storage usage")?
            .with_quota(quota)?;
        tx.commit().await?;
        Ok(usage)
    }
}

impl UploadTransaction {
    pub(crate) async fn organization_storage_usage_at(
        &mut self,
        workspace: &str,
        org_id: i64,
        at: Timestamp,
    ) -> Result<StorageUsage, sqlx::Error> {
        storage_query!(self, usage_query!(workspace, org_id, at), fetch_one)
    }

    pub(crate) async fn organization_storage_fits(
        &mut self,
        workspace: &str,
        org_id: i64,
        quota: i64,
        change: i128,
    ) -> Result<bool, sqlx::Error> {
        let usage = self
            .organization_storage_usage_at(workspace, org_id, Timestamp::now())
            .await?;
        let total = usage.used() + i128::from(usage.reserved_bytes);
        Ok(total + change <= i128::from(quota))
    }
}

// Trashed repositories still occupy storage. Package digests count once per
// workspace even when several versions or staged uploads reference them.
const STORAGE_USAGE: &str = "WITH scope_repos AS (
        SELECT r.id, r.size_bytes FROM repos r
        JOIN repository_workspaces w ON w.repo_id = r.id WHERE w.workspace_id = $1
    ), scope_packages AS (
        SELECT p.id FROM packages p JOIN namespace_workspaces w
            ON w.kind = 'organization' AND w.namespace_id = p.org_id
        WHERE w.workspace_id = $1
    ), package_digests AS (
        SELECT v.digest FROM package_versions v JOIN scope_packages p ON p.id = v.package_id
        UNION
        SELECT b.digest FROM package_version_blobs b JOIN package_versions v ON v.id = b.version_id
            JOIN scope_packages p ON p.id = v.package_id
        UNION
        SELECT u.digest FROM package_uploaded_blobs u JOIN scope_packages p ON p.id = u.package_id
        WHERE u.uploaded_at > $2
    )
    SELECT CAST(COALESCE((SELECT SUM(size_bytes) FROM scope_repos), 0) AS BIGINT) AS git_bytes,
           CAST(COALESCE((SELECT SUM(l.size) FROM lfs_objects l JOIN scope_repos r ON r.id = l.repo_id), 0) AS BIGINT) AS lfs_bytes,
           CAST(COALESCE((SELECT SUM(a.size_bytes) FROM release_assets a JOIN releases v ON v.id = a.release_id
                      JOIN scope_repos r ON r.id = v.repo_id), 0) AS BIGINT) AS release_bytes,
           CAST(COALESCE((SELECT SUM(a.size_bytes) FROM ci_artifacts a JOIN pipelines p ON p.id = a.pipeline_id
                      JOIN scope_repos r ON r.id = p.repo_id), 0) AS BIGINT) AS artifact_bytes,
           CAST(COALESCE((SELECT SUM(c.blob_size) FROM ci_cache c JOIN scope_repos r ON r.id = c.repo_id), 0) AS BIGINT) AS cache_bytes,
           CAST(COALESCE((SELECT SUM(b.size) FROM package_digests d JOIN package_blobs b ON b.digest = d.digest), 0) AS BIGINT) AS package_bytes,
           CAST(COALESCE((SELECT SUM(size_bytes) FROM storage_upload_reservations
                      WHERE org_id = $3 AND expires_at > $4), 0) AS BIGINT) AS reserved_bytes";
