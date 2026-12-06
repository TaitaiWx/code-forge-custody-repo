use anyhow::{Context, Result, anyhow};

use super::{
    OciObjectKind, PendingRegistryFile, Pool, RegistryFile, RegistryPublishCredential,
    RegistryPublishError, RegistryTarget, oci::upload_cutoff, query_packages,
};
use crate::{
    Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

const SESSION: &str = "uuid = $1 AND registry = 'docker' AND actor_id = $2
    AND (package_id = $3 OR package_id IS NULL) AND started_at > $4";

#[derive(Eq, Hash, PartialEq)]
pub struct OciReference {
    pub digest: String,
    pub kind: OciObjectKind,
}

pub enum OciDependency {
    Indexed(OciReference),
    LegacyRoot(String),
}

pub struct OciManifestPublication<'a> {
    pub file: RegistryFile<'a>,
    pub media_type: &'a str,
    pub metadata: &'a str,
    pub package_id: Option<i64>,
    pub dependencies: &'a [OciDependency],
    pub references: &'a [OciReference],
}

pub enum OciUploadChange {
    Bind,
    Advance { offset: i64, size: i64 },
    Cancel,
}

impl Store {
    pub async fn start_oci_upload(
        &self,
        target: RegistryTarget<'_>,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<String, RegistryPublishError> {
        let mut publication = self
            .open_registry_metadata(&target, actor, credential)
            .await?;
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)
            .map_err(|error| anyhow!("generate upload session ID: {error}"))?;
        let id = hex::encode(random);
        storage_query!(&mut publication.tx, sqlx::query(
            "INSERT INTO package_uploads (uuid, registry, started_at, actor_id, package_id) VALUES ($1, 'docker', $2, $3, $4)"
        ).bind(&id).bind(now()).bind(actor).bind(publication.id), execute).context("start OCI upload")?;
        publication.prepare_commit().await?.commit().await?;
        Ok(id)
    }

    pub async fn oci_upload_size(
        &self,
        session: &str,
        package: i64,
        actor: i64,
    ) -> Result<Option<i64>> {
        let sql = format!("SELECT bytes_written FROM package_uploads WHERE {SESSION}");
        query_packages!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(session)
            .bind(actor)
            .bind(package)
            .bind(upload_cutoff())
            .fetch_optional(pool)
            .await)
        .context("read scoped OCI upload")
    }

    /// The caller owns the shared-volume upload file lock. Recheck both the
    /// user credential and the session binding before changing its offset.
    pub async fn change_oci_upload(
        &self,
        target: RegistryTarget<'_>,
        session: &str,
        package: i64,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
        change: OciUploadChange,
    ) -> Result<i64, RegistryPublishError> {
        let mut publication = self
            .open_registry_metadata(&target, actor, credential)
            .await?;
        if publication.id != package {
            return Err(RegistryPublishError::UploadMissing);
        }
        let cutoff = upload_cutoff();
        let result = match change {
            OciUploadChange::Bind => {
                let sql = format!("UPDATE package_uploads SET package_id = $3 WHERE {SESSION} RETURNING bytes_written");
                storage_query!(&mut publication.tx, sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(session).bind(actor).bind(package)
                    .bind(&cutoff), fetch_optional)
            }
            OciUploadChange::Advance { offset, size } => {
                let sql = format!("UPDATE package_uploads SET package_id = $3, bytes_written = $6
                    WHERE {SESSION} AND bytes_written = $5 RETURNING bytes_written");
                storage_query!(&mut publication.tx, sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(session).bind(actor).bind(package)
                    .bind(&cutoff).bind(offset).bind(size), fetch_optional)
            }
            OciUploadChange::Cancel => {
                let sql = format!("DELETE FROM package_uploads WHERE {SESSION} RETURNING bytes_written");
                storage_query!(&mut publication.tx, sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(session).bind(actor).bind(package)
                    .bind(&cutoff), fetch_optional)
            }
        }.context("change scoped OCI upload")?.ok_or(RegistryPublishError::UploadMissing)?;
        publication.prepare_commit().await?.commit().await?;
        Ok(result)
    }

    pub async fn prepare_oci_blob(
        &self,
        file: RegistryFile<'_>,
        session: Option<(&str, i64, i64)>,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<PendingRegistryFile, RegistryPublishError> {
        let mut publication = self
            .open_registry_publication(&file.target, actor, credential)
            .await?;
        if let Some((session, package, offset)) = session {
            if package != publication.id {
                return Err(RegistryPublishError::UploadMissing);
            }
            let sql = format!(
                "DELETE FROM package_uploads WHERE {SESSION} AND bytes_written = $5 RETURNING uuid"
            );
            storage_query!(
                &mut publication.tx,
                sqlx::query_scalar::<_, String>(sqlx::AssertSqlSafe(sql))
                    .bind(session)
                    .bind(actor)
                    .bind(package)
                    .bind(upload_cutoff())
                    .bind(offset),
                fetch_optional
            )
            .context("complete scoped OCI upload")?
            .ok_or(RegistryPublishError::UploadMissing)?;
        }
        publication
            .record_blob(file.digest, file.size, "application/octet-stream")
            .await?;
        storage_query!(&mut publication.tx, sqlx::query(
            "INSERT INTO package_uploaded_blobs (package_id, digest, uploaded_at) VALUES ($1, $2, $3)
             ON CONFLICT (package_id, digest) DO UPDATE SET uploaded_at = EXCLUDED.uploaded_at"
        ).bind(publication.id).bind(file.digest).bind(now()), execute).context("link uploaded blob to OCI package")?;
        publication.prepare_commit().await
    }

    pub async fn prepare_oci_manifest(
        &self,
        document: OciManifestPublication<'_>,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<PendingRegistryFile, RegistryPublishError> {
        let mut publication = self
            .open_registry_publication(&document.file.target, actor, credential)
            .await?;
        if document.package_id.is_some_and(|id| id != publication.id)
            || (document.package_id.is_none() && !document.dependencies.is_empty())
        {
            return Err(RegistryPublishError::ReferenceMissing);
        }
        for dependency in document.dependencies {
            lock_dependency(&mut publication.tx, publication.id, dependency).await?;
        }
        let file = document.file;
        publication
            .record_blob(file.digest, file.size, document.media_type)
            .await?;
        let id = storage_query!(&mut publication.tx, sqlx::query_scalar::<_, i64>(
            "INSERT INTO package_versions (package_id, version, digest, size, metadata, uploaded_by, uploaded_at, oci_scoped)
             VALUES ($1, $2, $3, $4, $5, $6, $7, 1)
             ON CONFLICT (package_id, version) DO UPDATE SET digest = EXCLUDED.digest, size = EXCLUDED.size,
              metadata = EXCLUDED.metadata, uploaded_by = EXCLUDED.uploaded_by,
              uploaded_at = EXCLUDED.uploaded_at, oci_scoped = 1 RETURNING id"
        ).bind(publication.id).bind(file.target.version).bind(file.digest).bind(file.size).bind(document.metadata)
            .bind(actor).bind(now()), fetch_one).context("publish scoped OCI manifest")?;
        storage_query!(
            &mut publication.tx,
            sqlx::query("DELETE FROM package_version_blobs WHERE version_id = $1").bind(id),
            execute
        )
        .context("replace OCI manifest references")?;
        for reference in document.references {
            storage_query!(&mut publication.tx, sqlx::query(
                "INSERT INTO package_version_blobs (version_id, digest, kind) VALUES ($1, $2, $3)"
            ).bind(id).bind(&reference.digest).bind(reference.kind.name()), execute)
            .context("record scoped OCI reference")?;
        }
        publication.prepare_commit().await
    }

    pub async fn delete_oci_tag(
        &self,
        target: RegistryTarget<'_>,
        package: i64,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<bool, RegistryPublishError> {
        let mut publication = self
            .open_registry_metadata(&target, actor, credential)
            .await?;
        if publication.id != package {
            return Ok(false);
        }
        let deleted =
            storage_query!(&mut publication.tx, sqlx::query_scalar::<_, i64>(
            "DELETE FROM package_versions WHERE package_id = $1 AND version = $2 RETURNING id"
        ).bind(package).bind(target.version), fetch_optional)
            .context("delete OCI tag")?;
        publication.prepare_commit().await?.commit().await?;
        Ok(deleted.is_some())
    }
}

async fn lock_dependency(
    tx: &mut UploadTransaction,
    package: i64,
    dependency: &OciDependency,
) -> Result<(), RegistryPublishError> {
    let (digest, check_root) = match dependency {
        OciDependency::LegacyRoot(digest) => (digest.as_str(), true),
        OciDependency::Indexed(reference) => (
            reference.digest.as_str(),
            reference.kind == OciObjectKind::Manifest,
        ),
    };
    if check_root {
        let lock = tx.locking_sql("", " FOR SHARE");
        let sql = format!(
            "SELECT id FROM package_versions WHERE package_id = $1 AND digest = $2 ORDER BY id LIMIT 1{lock}"
        );
        let root = storage_query!(
            tx,
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
                .bind(package)
                .bind(digest),
            fetch_optional
        )
        .context("lock OCI dependency root")?;
        if root.is_some() {
            return Ok(());
        }
    }
    if let OciDependency::Indexed(reference) = dependency {
        let lock = tx.locking_sql("", " FOR SHARE OF v, r");
        let sql = format!("SELECT v.id FROM package_versions v JOIN package_version_blobs r ON r.version_id = v.id
            WHERE v.package_id = $1 AND r.digest = $2 AND r.kind = $3 ORDER BY v.id LIMIT 1{lock}");
        let linked = storage_query!(
            tx,
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
                .bind(package)
                .bind(digest)
                .bind(reference.kind.name()),
            fetch_optional
        )
        .context("lock scoped OCI dependency")?;
        if linked.is_some() {
            return Ok(());
        }
        if reference.kind == OciObjectKind::Blob {
            let lock = tx.locking_sql("", " FOR SHARE");
            let sql = format!(
                "SELECT package_id FROM package_uploaded_blobs WHERE package_id = $1
                AND digest = $2 AND uploaded_at > $3{lock}"
            );
            let staged = storage_query!(
                tx,
                sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
                    .bind(package)
                    .bind(digest)
                    .bind(upload_cutoff()),
                fetch_optional
            )
            .context("lock uploaded OCI dependency")?;
            if staged.is_some() {
                return Ok(());
            }
        }
    }
    Err(RegistryPublishError::ReferenceMissing)
}
