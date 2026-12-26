use anyhow::{Context, Result};
use jiff::Timestamp;
use sha2::{Digest, Sha256};

use super::{Pool, RegistryResource, RegistryScope, query_packages, tokens::PASSWORD_POLICY};
use crate::{
    AccountCredential, Store, VerifiedPassword,
    account_credentials::lock_account_credential,
    authentication::ACTIVE_USER,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

pub struct RegistryTarget<'a> {
    pub owner: &'a str,
    pub registry: &'a str,
    pub scope: &'a str,
    pub name: &'a str,
    pub version: &'a str,
}

pub struct RegistryFile<'a> {
    pub target: RegistryTarget<'a>,
    pub digest: &'a str,
    pub size: i64,
}

pub enum RegistryPublishCredential<'a> {
    Token(&'a [u8]),
    Session(&'a str),
    Password(&'a VerifiedPassword),
}

pub enum RegistryPublishError {
    Denied,
    QuotaExceeded,
    UploadMissing,
    ReferenceMissing,
    Conflict,
    Invalid,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for RegistryPublishError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

pub struct PendingRegistryFile(UploadTransaction);

impl PendingRegistryFile {
    pub async fn commit(self) -> Result<()> {
        self.0.commit().await.context("commit registry publication")
    }
}

#[derive(sqlx::FromRow)]
struct Namespace {
    owner_id: Option<i64>,
    org_id: Option<i64>,
    owner_login: String,
}

pub(super) struct Publication {
    pub(super) tx: UploadTransaction,
    pub(super) id: i64,
    quota: Option<(String, i64, i64)>,
    previous: i64,
}

impl Store {
    pub async fn can_publish_registry_file(
        &self,
        target: RegistryTarget<'_>,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        let Some(owner) = resolve_owner(&mut tx, &target).await? else {
            return Ok(false);
        };
        can_publish(&mut tx, &owner, &target, actor, credential).await
    }

    /// The caller holds the registry GC lock until the content is installed
    /// and this transaction commits. A staged file is never visible first.
    pub async fn prepare_registry_file(
        &self,
        file: RegistryFile<'_>,
        metadata: &str,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<PendingRegistryFile, RegistryPublishError> {
        let mut publication = self
            .open_registry_publication(&file.target, actor, credential)
            .await?;
        publication
            .record_blob(file.digest, file.size, "application/octet-stream")
            .await?;
        publication
            .record_version(
                file.target.version,
                file.digest,
                file.size,
                metadata,
                actor,
                file.target.registry != "maven",
            )
            .await?;
        publication.prepare_commit().await
    }

    pub(super) async fn open_registry_publication(
        &self,
        target: &RegistryTarget<'_>,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<Publication, RegistryPublishError> {
        self.open_registry_target(target, actor, credential, true)
            .await
    }

    pub(super) async fn open_registry_metadata(
        &self,
        target: &RegistryTarget<'_>,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
    ) -> Result<Publication, RegistryPublishError> {
        self.open_registry_target(target, actor, credential, false)
            .await
    }

    async fn open_registry_target(
        &self,
        target: &RegistryTarget<'_>,
        actor: i64,
        credential: RegistryPublishCredential<'_>,
        measure_growth: bool,
    ) -> Result<Publication, RegistryPublishError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin registry publication")?;
        let owner = resolve_owner(&mut tx, target)
            .await?
            .ok_or(RegistryPublishError::Denied)?;
        let quota = match owner.org_id.filter(|_| measure_growth) {
            Some(org) => namespace_quota(&mut tx, org).await?,
            None => None,
        };
        if !can_publish(&mut tx, &owner, target, actor, credential).await? {
            return Err(RegistryPublishError::Denied);
        }
        let previous = match &quota {
            Some((workspace, root, _)) => {
                tx.organization_storage_usage_at(workspace, *root, Timestamp::now())
                    .await
                    .context("measure package storage before publication")?
                    .package_bytes
            }
            None => 0,
        };
        let stamp = now();
        let id = storage_query!(&mut tx, sqlx::query_scalar::<_, i64>(
            "INSERT INTO packages (owner_id, org_id, owner_login, registry, scope, name, created_at, updated_at)
             VALUES ($1, $2, $3, $4, $5, $6, $7, $7)
             ON CONFLICT (owner_login, registry, scope, name) DO UPDATE SET updated_at = EXCLUDED.updated_at
             WHERE packages.deleted_at = '' AND packages.owner_id IS NOT DISTINCT FROM EXCLUDED.owner_id
                   AND packages.org_id IS NOT DISTINCT FROM EXCLUDED.org_id RETURNING id"
        ).bind(owner.owner_id).bind(owner.org_id).bind(owner.owner_login).bind(target.registry).bind(target.scope)
            .bind(target.name).bind(&stamp), fetch_optional).context("open package for publication")?
            .ok_or(RegistryPublishError::Denied)?;
        Ok(Publication {
            tx,
            id,
            quota,
            previous,
        })
    }

    pub async fn register_unreferenced_registry_blob(&self, digest: &str, size: i64) -> Result<()> {
        self.require_write_access()?;
        let sql = "INSERT INTO package_blobs (digest, size, media_type, refcount, created_at)
                   VALUES ($1, $2, 'application/octet-stream', 0, $3) ON CONFLICT (digest) DO NOTHING";
        query_packages!(self, |pool| sqlx::query(sql)
            .bind(digest)
            .bind(size)
            .bind(now())
            .execute(pool)
            .await
            .map(|_| ()))
        .context("register a blob for registry garbage collection")
    }
}

impl Publication {
    pub(super) async fn record_version(
        &mut self,
        version: &str,
        digest: &str,
        size: i64,
        metadata: &str,
        actor: i64,
        immutable: bool,
    ) -> Result<(), RegistryPublishError> {
        let update = if immutable {
            "ON CONFLICT (package_id, version) DO UPDATE SET digest = package_versions.digest
             WHERE package_versions.digest = EXCLUDED.digest"
        } else {
            "ON CONFLICT (package_id, version) DO UPDATE SET digest = EXCLUDED.digest, size = EXCLUDED.size,
                metadata = EXCLUDED.metadata, uploaded_by = EXCLUDED.uploaded_by, uploaded_at = EXCLUDED.uploaded_at"
        };
        let sql = format!("INSERT INTO package_versions (package_id, version, digest, size, metadata, uploaded_by, uploaded_at)
            VALUES ($1, $2, $3, $4, $5, $6, $7) {update} RETURNING id");
        storage_query!(
            &mut self.tx,
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
                .bind(self.id)
                .bind(version)
                .bind(digest)
                .bind(size)
                .bind(metadata)
                .bind(actor)
                .bind(now()),
            fetch_optional
        )
        .context("publish package version")?
        .ok_or(RegistryPublishError::Conflict)?;
        Ok(())
    }
    pub(super) async fn record_blob(
        &mut self,
        digest: &str,
        size: i64,
        media_type: &str,
    ) -> Result<()> {
        let blob = storage_query!(&mut self.tx, sqlx::query_scalar::<_, String>(
            "INSERT INTO package_blobs (digest, size, media_type, refcount, created_at)
             VALUES ($1, $2, $3, 1, $4)
             ON CONFLICT (digest) DO UPDATE SET refcount = package_blobs.refcount + 1, created_at = EXCLUDED.created_at
             WHERE package_blobs.size = EXCLUDED.size RETURNING digest"
        ).bind(digest).bind(size).bind(media_type).bind(now()), fetch_optional).context("register package content")?;
        if blob.is_none() {
            anyhow::bail!("package blob size does not match its digest record");
        }
        Ok(())
    }

    pub(super) async fn prepare_commit(
        mut self,
    ) -> Result<PendingRegistryFile, RegistryPublishError> {
        if let Some((workspace, root, limit)) = self.quota {
            let usage = self
                .tx
                .organization_storage_usage_at(&workspace, root, Timestamp::now())
                .await
                .context("measure package storage after publication")?;
            if usage.package_bytes > self.previous
                && usage.used() + i128::from(usage.reserved_bytes) > i128::from(limit)
            {
                return Err(RegistryPublishError::QuotaExceeded);
            }
        }
        Ok(PendingRegistryFile(self.tx))
    }
}

async fn resolve_owner(
    tx: &mut UploadTransaction,
    file: &RegistryTarget<'_>,
) -> Result<Option<Namespace>> {
    let before: Option<Namespace> = storage_query!(tx, sqlx::query_as(
        "SELECT owner_id, org_id, owner_login FROM packages WHERE owner_login = $1 AND registry = $2 AND scope = $3
         AND name = $4 AND deleted_at = ''"
    ).bind(file.owner).bind(file.registry).bind(file.scope).bind(file.name), fetch_optional).context("resolve existing package owner")?;
    if before.is_some() {
        return Ok(before);
    }
    if file.registry == "docker" {
        let mut aliases: Vec<Namespace> = storage_query!(tx, sqlx::query_as(
            "SELECT owner_id, org_id, owner_login FROM packages WHERE LOWER(owner_login) = LOWER($1)
             AND registry = 'docker' AND scope = $2 AND name = $3 AND deleted_at = '' LIMIT 2"
        ).bind(file.owner).bind(file.scope).bind(file.name), fetch_all)
        .context("resolve existing lowercase OCI namespace")?;
        match aliases.len() {
            0 => {}
            1 => return Ok(aliases.pop()),
            _ => return Ok(None),
        }
    }
    storage_query!(tx, sqlx::query_as(
        "SELECT owner_id, org_id, owner_login FROM (
            SELECT CAST(NULL AS BIGINT) AS owner_id, id AS org_id, CAST(name AS TEXT) AS owner_login, 0 AS preference
            FROM orgs WHERE LOWER(CAST(name AS TEXT)) = LOWER($1)
            UNION ALL
            SELECT id, CAST(NULL AS BIGINT), CAST(username AS TEXT), 1 FROM users
            WHERE LOWER(CAST(username AS TEXT)) = LOWER($1) AND deleted_at = '' AND retired_at = ''
         ) AS owners ORDER BY preference, CASE WHEN owner_login = $1 THEN 0 ELSE 1 END LIMIT 1"
    ).bind(file.owner), fetch_optional).context("resolve package namespace")
}

async fn can_publish(
    tx: &mut UploadTransaction,
    owner: &Namespace,
    target: &RegistryTarget<'_>,
    actor: i64,
    credential: RegistryPublishCredential<'_>,
) -> Result<bool> {
    let resource = if target.registry == "docker" && target.scope.is_empty() {
        RegistryResource::Image {
            owner: target.owner,
            name: target.name,
        }
    } else {
        RegistryResource::Unscoped
    };
    match authorized_account(tx, actor, credential, resource).await? {
        None => Ok(false),
        Some(admin) if admin || owner.owner_id == Some(actor) => Ok(true),
        Some(_) => match owner.org_id {
            Some(org) => Ok(matches!(
                organization_role(tx, org, actor).await?.as_deref(),
                Some("owner" | "admin")
            )),
            None => Ok(false),
        },
    }
}

async fn namespace_quota(
    tx: &mut UploadTransaction,
    org: i64,
) -> Result<Option<(String, i64, i64)>> {
    let sql = tx.locking_sql(
        "SELECT w.workspace_id, o.id, o.storage_quota_bytes FROM namespace_workspaces w JOIN orgs o ON o.id = w.owner_id
         WHERE w.kind = 'organization' AND w.namespace_id = $1 AND o.parent_id IS NULL",
        "SELECT w.workspace_id, o.id, o.storage_quota_bytes FROM namespace_workspaces w JOIN orgs o ON o.id = w.owner_id
         WHERE w.kind = 'organization' AND w.namespace_id = $1 AND o.parent_id IS NULL FOR UPDATE OF o",
    );
    let (workspace, root, quota): (String, i64, i64) =
        storage_query!(tx, sqlx::query_as(sql).bind(org), fetch_one)
            .context("lock package namespace quota")?;
    Ok((quota > 0).then_some((workspace, root, quota)))
}

async fn authorized_account(
    tx: &mut UploadTransaction,
    actor: i64,
    credential: RegistryPublishCredential<'_>,
    resource: RegistryResource<'_>,
) -> Result<Option<bool>> {
    let lock = tx.locking_sql("", " FOR SHARE OF u");
    let sql = format!("SELECT u.is_admin <> 0 FROM users u WHERE u.id = $1 AND {ACTIVE_USER}
        AND (u.is_admin <> 0 OR NOT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0)){lock}");
    let Some(admin) = storage_query!(
        tx,
        sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(sql)).bind(actor),
        fetch_optional
    )
    .context("recheck registry publisher account")?
    else {
        return Ok(None);
    };
    let active = match credential {
        RegistryPublishCredential::Session(token) => {
            lock_account_credential(tx, actor, AccountCredential::BrowserSession(token)).await?
        }
        RegistryPublishCredential::Password(VerifiedPassword(password)) => {
            let sql = format!(
                "SELECT EXISTS (SELECT 1 FROM users u WHERE u.id = $1 AND u.id = $2
                AND u.password_hash = $3 AND {PASSWORD_POLICY})"
            );
            storage_query!(
                tx,
                sqlx::query_scalar::<_, bool>(sqlx::AssertSqlSafe(sql))
                    .bind(actor)
                    .bind(password.id)
                    .bind(&password.password_hash),
                fetch_one
            )
            .context("recheck registry publisher password")?
        }
        RegistryPublishCredential::Token(token) => {
            let sql = tx.locking_sql(
                "SELECT scope, expires_at FROM registry_tokens WHERE user_id = $1 AND token_hash = $2",
                "SELECT scope, expires_at FROM registry_tokens WHERE user_id = $1 AND token_hash = $2 FOR SHARE",
            );
            let row: Option<(String, String)> = storage_query!(
                tx,
                sqlx::query_as(sql)
                    .bind(actor)
                    .bind(hex::encode(Sha256::digest(token))),
                fetch_optional
            )
            .context("recheck registry publisher token")?;
            row.is_some_and(|(scope, expiry)| {
                RegistryScope::from_record(scope).allows(true, resource)
                    && (expiry.is_empty()
                        || expiry
                            .parse::<Timestamp>()
                            .is_ok_and(|at| at > Timestamp::now()))
            })
        }
    };
    Ok(active.then_some(admin))
}

async fn organization_role(
    tx: &mut UploadTransaction,
    org: i64,
    actor: i64,
) -> Result<Option<String>> {
    let lock = tx.locking_sql("", " FOR SHARE OF m");
    let sql = format!("WITH RECURSIVE lineage(id, parent_id, depth) AS (
        SELECT id, parent_id, 1 FROM orgs WHERE id = $1
        UNION ALL SELECT o.id, o.parent_id, a.depth + 1 FROM orgs o JOIN lineage a ON o.id = a.parent_id WHERE a.depth < 20
    ) SELECT m.role FROM lineage a JOIN org_members m ON m.org_id = a.id
      WHERE m.user_id = $2 AND m.role <> '' ORDER BY a.depth LIMIT 1{lock}");
    storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(org)
            .bind(actor),
        fetch_optional
    )
    .context("check registry publisher organization role")
}
