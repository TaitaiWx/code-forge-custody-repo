mod maintenance;
mod npm;
mod oci;
mod oci_write;
mod publish;
mod tokens;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::{Identity, Pool, Store};

pub use maintenance::{RegistryBlob, RegistryManifestRoot};
pub use npm::{NpmPackageState, NpmRelease, NpmRevisionChange};
pub use oci::OciObjectKind;
pub use oci_write::{OciDependency, OciManifestPublication, OciReference, OciUploadChange};
pub use publish::{
    PendingRegistryFile, RegistryFile, RegistryPublishCredential, RegistryPublishError,
    RegistryTarget,
};
pub use tokens::{RegistryResource, RegistryScope, RegistryToken};

const PACKAGE_FIELDS: &str = "p.id, COALESCE(p.owner_id, 0) AS owner_id, p.org_id,
    p.owner_login, p.registry, p.scope, p.name, p.visibility, p.description, p.created_at, p.updated_at";
const VERSION_FIELDS: &str = "id, package_id, version, digest, size, metadata,
    COALESCE(uploaded_by, 0) AS uploaded_by, uploaded_at";

// Cap organization ancestor traversal depth and recheck the authenticated
// viewer alongside the package ACL in the same read.
const CAN_READ: &str = "(p.visibility = 'public' OR EXISTS (
    SELECT 1 FROM users u WHERE u.id = $1 AND u.deleted_at = '' AND u.retired_at = ''
    AND (u.is_admin <> 0 OR p.owner_id = u.id OR EXISTS (
        WITH RECURSIVE inherited_org (id, parent_id, depth) AS (
            SELECT o.id, o.parent_id, 1 FROM orgs o WHERE o.id = p.org_id
            UNION ALL
            SELECT o.id, o.parent_id, a.depth + 1 FROM orgs o
            JOIN inherited_org a ON o.id = a.parent_id WHERE a.depth < 20
        )
        SELECT 1 FROM inherited_org a JOIN org_members m ON m.org_id = a.id
        WHERE m.user_id = u.id AND m.role <> ''
    ))
))";

#[derive(Serialize, sqlx::FromRow)]
pub struct Package {
    pub id: i64,
    pub owner_id: i64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub org_id: Option<i64>,
    pub owner_login: String,
    pub registry: String,
    pub scope: String,
    pub name: String,
    pub visibility: String,
    pub description: String,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct PackageSummary {
    pub id: i64,
    pub owner: String,
    pub registry: String,
    pub scope: String,
    pub name: String,
    pub visibility: String,
    pub description: String,
    pub updated_at: String,
    pub version_count: i64,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct PackageVersion {
    pub id: i64,
    pub package_id: i64,
    pub version: String,
    pub digest: String,
    pub size: i64,
    pub metadata: String,
    pub uploaded_by: i64,
    pub uploaded_at: String,
}

pub enum PackageAccess {
    Missing,
    Private,
    Readable(Box<Package>),
}

macro_rules! query_packages {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

pub(super) use query_packages;

impl Store {
    pub async fn readable_packages(
        &self,
        owner: &str,
        registry: Option<&str>,
        viewer: Option<&Identity>,
    ) -> Result<Vec<PackageSummary>> {
        let sql = format!(
            "SELECT p.id, p.owner_login AS owner, p.registry, p.scope, p.name,
            p.visibility, p.description, p.updated_at,
            (SELECT COUNT(*) FROM package_versions v WHERE v.package_id = p.id) AS version_count
            FROM packages p WHERE p.owner_login = $2 AND p.deleted_at = ''
            AND (CAST($3 AS TEXT) IS NULL OR p.registry = $3) AND {CAN_READ}
            ORDER BY p.updated_at DESC, p.id DESC"
        );
        query_packages!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(viewer.map(|u| u.id))
            .bind(owner)
            .bind(registry)
            .fetch_all(pool)
            .await)
        .context("list readable packages")
    }

    pub async fn package_access(
        &self,
        owner: &str,
        registry: &str,
        scope: &str,
        name: &str,
        viewer: Option<&Identity>,
    ) -> Result<PackageAccess> {
        #[derive(sqlx::FromRow)]
        struct Row {
            #[sqlx(flatten)]
            package: Package,
            allowed: bool,
        }
        let sql = format!("SELECT {PACKAGE_FIELDS}, {CAN_READ} AS allowed FROM packages p
            WHERE p.owner_login = $2 AND p.registry = $3 AND p.scope = $4 AND p.name = $5 AND p.deleted_at = ''");
        let mut row: Option<Row> =
            query_packages!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(viewer.map(|u| u.id))
                .bind(owner)
                .bind(registry)
                .bind(scope)
                .bind(name)
                .fetch_optional(pool)
                .await)
            .context("resolve package access")?;
        // Docker clients address repositories in lowercase. Keep exact names
        // authoritative and only resolve a lowercase alias when it is unique.
        if row.is_none() && registry == "docker" {
            let sql = format!(
                "SELECT {PACKAGE_FIELDS}, {CAN_READ} AS allowed FROM packages p
                WHERE LOWER(p.owner_login) = LOWER($2) AND p.registry = $3 AND p.scope = $4
                  AND p.name = $5 AND p.deleted_at = '' LIMIT 2"
            );
            let mut matches: Vec<Row> =
                query_packages!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(viewer.map(|u| u.id))
                    .bind(owner)
                    .bind(registry)
                    .bind(scope)
                    .bind(name)
                    .fetch_all(pool)
                    .await)
                .context("resolve lowercase OCI namespace")?;
            if matches.len() == 1 {
                row = matches.pop();
            }
        }
        Ok(match row {
            None => PackageAccess::Missing,
            Some(row) if row.allowed => PackageAccess::Readable(Box::new(row.package)),
            Some(_) => PackageAccess::Private,
        })
    }

    pub async fn package_versions(&self, id: i64) -> Result<Vec<PackageVersion>> {
        let sql = format!(
            "SELECT {VERSION_FIELDS} FROM package_versions WHERE package_id = $1
            ORDER BY rtrim(uploaded_at, 'Z') DESC, id DESC"
        );
        query_packages!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .fetch_all(pool)
            .await)
        .context("list package versions")
    }

    pub async fn package_version(&self, id: i64, version: &str) -> Result<Option<PackageVersion>> {
        let sql = format!(
            "SELECT {VERSION_FIELDS} FROM package_versions WHERE package_id = $1 AND version = $2"
        );
        query_packages!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(version)
            .fetch_optional(pool)
            .await)
        .context("load package version")
    }

    pub async fn package_tag_page(
        &self,
        id: i64,
        after: Option<&str>,
        limit: i64,
    ) -> Result<Vec<String>> {
        let collation = match &self.pool {
            Pool::Sqlite(_) => "BINARY",
            Pool::Postgres(_) => "\"C\"",
        };
        let sql = format!(
            "SELECT version FROM package_versions WHERE package_id = $1 AND version NOT LIKE '%:%'
            AND (CAST($2 AS TEXT) IS NULL OR version COLLATE {collation} > $2)
            ORDER BY version COLLATE {collation} LIMIT $3"
        );
        query_packages!(self, |pool| sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(after)
            .bind(limit)
            .fetch_all(pool)
            .await)
        .context("list OCI package tags")
    }
}
