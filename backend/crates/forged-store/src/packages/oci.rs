use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};

use super::{Pool, query_packages};
use crate::Store;

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub enum OciObjectKind {
    Manifest,
    Blob,
}

impl OciObjectKind {
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Blob => "blob",
            Self::Manifest => "manifest",
        }
    }
}

pub(super) fn upload_cutoff() -> String {
    (Timestamp::now() - SignedDuration::from_hours(24))
        .strftime("%Y-%m-%dT%H:%M:%S%.9fZ")
        .to_string()
}

impl Store {
    pub async fn package_has_oci_object(
        &self,
        package: i64,
        digest: &str,
        kind: OciObjectKind,
    ) -> Result<bool> {
        let uploaded_after = upload_cutoff();
        let query = "SELECT EXISTS (
            SELECT 1 FROM package_versions v JOIN package_version_blobs r ON v.id = r.version_id
            WHERE v.package_id = $1 AND r.digest = $2 AND r.kind = $3
            UNION ALL SELECT 1 FROM package_versions v
            WHERE $3 = 'manifest' AND v.package_id = $1 AND v.digest = $2
            UNION ALL SELECT 1 FROM package_uploaded_blobs u
            WHERE $3 = 'blob' AND u.package_id = $1 AND u.digest = $2 AND u.uploaded_at > $4
        )";
        let kind = kind.name();
        query_packages!(self, |pool| sqlx::query_scalar(query)
            .bind(package)
            .bind(digest)
            .bind(kind)
            .bind(&uploaded_after)
            .fetch_one(pool)
            .await)
        .context("check OCI object membership")
    }

    pub async fn unindexed_oci_roots(&self, package: i64) -> Result<Vec<String>> {
        query_packages!(self, |pool| sqlx::query_scalar(
            "SELECT DISTINCT digest FROM package_versions WHERE package_id = $1 AND oci_scoped = 0 AND digest <> ''"
        ).bind(package).fetch_all(pool).await).context("locate legacy OCI manifests")
    }
}
