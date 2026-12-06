mod monthly;
mod storage;
mod usage;

use anyhow::Context;
use serde::Serialize;

use crate::{
    AccountCredential, CiRequestContext, Pool, Store,
    account_credentials::{lock_account_credential, read_account_credential},
    catalog::now,
    lfs_write::{LfsUploadError, UploadTransaction, storage_query},
};

pub use monthly::OrganizationUsageStatement;
pub use storage::StorageUsage;
pub use usage::OrganizationUsageHistory;

const ROOT_WORKSPACE: &str = "FROM namespace_workspaces
    WHERE kind = 'organization' AND namespace_id = owner_id";

pub struct OrganizationResourceRead {
    tx: UploadTransaction,
    org_id: i64,
    pub is_root: bool,
}

#[derive(Serialize)]
pub struct CiWorkspaceLimits {
    pub pipeline_limit: i64,
    pub runner_job_limit: i64,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct CiWorkspaceCapacity {
    pipeline_limit: i64,
    runner_job_limit: i64,
    reserved_pipelines: i64,
    queued_pipelines: i64,
    running_runner_jobs: i64,
    queued_runner_jobs: i64,
}

pub enum OrganizationResourceUpdate {
    CiCapacity(CiWorkspaceLimits),
    StorageQuota(i64),
}

#[derive(Debug)]
pub enum OrganizationResourceError {
    NotFound,
    Unauthorized,
    Forbidden,
    InvalidLimits,
    InvalidQuota,
    InvalidRange,
    StatementUnavailable,
    Database(anyhow::Error),
}

impl From<anyhow::Error> for OrganizationResourceError {
    fn from(error: anyhow::Error) -> Self {
        Self::Database(error)
    }
}

impl From<sqlx::Error> for OrganizationResourceError {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error.into())
    }
}

impl From<LfsUploadError> for OrganizationResourceError {
    fn from(error: LfsUploadError) -> Self {
        Self::Database(error.into())
    }
}

macro_rules! query_pool {
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            crate::Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            crate::Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}
use query_pool;

impl Store {
    pub async fn organization_resource_id(&self, name: &str) -> anyhow::Result<Option<i64>> {
        let name_match = match &self.pool {
            Pool::Sqlite(_) => "$1",
            Pool::Postgres(_) => "CAST($1 AS citext)",
        };
        let sql = format!("SELECT id FROM orgs WHERE name = {name_match}");
        query_pool!(
            self,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(name),
            fetch_optional
        )
        .context("find organization resource scope")
    }

    pub async fn begin_organization_resource_read(
        &self,
        name: &str,
        actor_id: i64,
        credential: AccountCredential<'_>,
    ) -> Result<OrganizationResourceRead, OrganizationResourceError> {
        use OrganizationResourceError::*;
        // Keep the live account, credential, membership and resource values
        // on one snapshot without taking writer locks.
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => UploadTransaction::Sqlite(pool.begin().await?),
            Pool::Postgres(pool) => UploadTransaction::Postgres(
                pool.begin_with("BEGIN ISOLATION LEVEL REPEATABLE READ, READ ONLY")
                    .await?,
            ),
        };
        let actor_current: Option<bool> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT is_admin <> 0 FROM users
                WHERE id = $1 AND deleted_at = '' AND retired_at = ''"
            )
            .bind(actor_id),
            fetch_optional
        )?;
        let site_admin = actor_current.ok_or(Unauthorized)?;
        if !read_account_credential(&mut tx, actor_id, credential).await? {
            return Err(Unauthorized);
        }
        let name_match = tx.locking_sql("$1", "CAST($1 AS citext)");
        let sql = format!(
            "SELECT o.id, o.parent_id IS NULL,
                 EXISTS (SELECT 1 FROM org_members m WHERE m.org_id = o.id
                         AND m.user_id = $2 AND m.role IN ('owner', 'admin'))
             FROM orgs o WHERE o.name = {name_match}"
        );
        let (org_id, is_root, member_can_admin): (i64, bool, bool) = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(name)
                .bind(actor_id),
            fetch_optional
        )?
        .ok_or(NotFound)?;
        if !site_admin && !member_can_admin {
            return Err(Forbidden);
        }
        Ok(OrganizationResourceRead {
            tx,
            org_id,
            is_root,
        })
    }
}

impl OrganizationResourceRead {
    pub async fn ci_capacity(self) -> Result<CiWorkspaceCapacity, OrganizationResourceError> {
        let sql = format!(
            "WITH workspace AS (SELECT workspace_id {ROOT_WORKSPACE} AND namespace_id = $1),
             local_repos AS (
                 SELECT r.id, r.deleted_at FROM workspace w
                 JOIN repository_workspaces rw ON rw.workspace_id = w.workspace_id
                 JOIN repos r ON r.id = rw.repo_id
             ), pipeline_usage AS (
                 SELECT COUNT(CASE WHEN p.dispatch_until > 0 THEN 1 END) AS reserved,
                        COUNT(CASE WHEN p.dispatch_until = 0 AND p.dispatch_ready = 1 THEN 1 END) AS queued
                 FROM local_repos r JOIN pipelines p ON p.repo_id = r.id
                 WHERE p.status IN ('pending', 'running', 'awaiting_approval')
             ), runner_usage AS (
                 SELECT COUNT(CASE WHEN j.status = 'running' AND j.runner_id IS NOT NULL THEN 1 END) AS running,
                        COUNT(CASE WHEN j.status IN ('queued-external', 'queued-local', 'queued-shell') AND r.deleted_at = ''
                                   AND p.status IN ('pending', 'running', 'awaiting_approval') THEN 1 END) AS queued
                 FROM local_repos r JOIN pipelines p ON p.repo_id = r.id JOIN jobs j ON j.pipeline_id = p.id
                 WHERE j.status IN ('running', 'queued-external', 'queued-local', 'queued-shell')
             )
             SELECT CAST(COALESCE(s.pipeline_limit, 4) AS BIGINT) AS pipeline_limit,
                    CAST(COALESCE(s.runner_job_limit, 16) AS BIGINT) AS runner_job_limit,
                    p.reserved AS reserved_pipelines, p.queued AS queued_pipelines,
                    j.running AS running_runner_jobs, j.queued AS queued_runner_jobs
             FROM workspace w LEFT JOIN ci_workspace_dispatch s ON s.workspace_id = w.workspace_id
             CROSS JOIN pipeline_usage p CROSS JOIN runner_usage j"
        );
        let mut tx = self.tx;
        let capacity = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(self.org_id),
            fetch_optional
        )?
        .ok_or(OrganizationResourceError::NotFound)?;
        tx.commit().await?;
        Ok(capacity)
    }
}

impl Store {
    pub async fn update_organization_resources(
        &self,
        org_id: i64,
        update: OrganizationResourceUpdate,
        credential: AccountCredential<'_>,
        request: &CiRequestContext<'_>,
    ) -> Result<(), OrganizationResourceError> {
        use OrganizationResourceError::*;

        match &update {
            OrganizationResourceUpdate::CiCapacity(limits)
                if !(1..=1024).contains(&limits.pipeline_limit)
                    || !(1..=4096).contains(&limits.runner_job_limit) =>
            {
                return Err(InvalidLimits);
            }
            OrganizationResourceUpdate::StorageQuota(quota)
                if !(0..=(1i64 << 53) - 1).contains(quota) =>
            {
                return Err(InvalidQuota);
            }
            _ => (),
        }

        let mut tx = self.begin_storage_transaction().await?;
        let admin = lock_resource_admin(&mut tx, org_id, credential, request).await?;

        let (action, detail) = match update {
            OrganizationResourceUpdate::CiCapacity(limits) => {
                let sql = format!(
                    "INSERT INTO ci_workspace_dispatch (workspace_id, pipeline_limit, runner_job_limit)
                     SELECT workspace_id, $1, $2 {ROOT_WORKSPACE} AND namespace_id = $3
                     ON CONFLICT (workspace_id) DO UPDATE SET pipeline_limit = excluded.pipeline_limit,
                         runner_job_limit = excluded.runner_job_limit
                     RETURNING workspace_id"
                );
                let _: String = storage_query!(
                    &mut tx,
                    sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                        .bind(limits.pipeline_limit as i32)
                        .bind(limits.runner_job_limit as i32)
                        .bind(org_id),
                    fetch_optional
                )?
                .ok_or(NotFound)?;
                ("org.ci_capacity.update", serde_json::json!(limits))
            }
            OrganizationResourceUpdate::StorageQuota(quota) => {
                storage_query!(
                    &mut tx,
                    sqlx::query("UPDATE orgs SET storage_quota_bytes = $1 WHERE id = $2 AND parent_id IS NULL")
                        .bind(quota)
                        .bind(org_id),
                    execute
                )?;
                (
                    "org.storage_quota.update",
                    serde_json::json!({ "quota_bytes": quota }),
                )
            }
        };
        admin.audit(&mut tx, request, action, detail).await?;
        tx.commit().await?;
        Ok(())
    }
}

struct OrganizationResourceAdmin {
    org_id: i64,
    org_name: String,
    actor_name: String,
}

async fn lock_resource_admin(
    tx: &mut UploadTransaction,
    org_id: i64,
    credential: AccountCredential<'_>,
    request: &CiRequestContext<'_>,
) -> Result<OrganizationResourceAdmin, OrganizationResourceError> {
    use OrganizationResourceError::*;
    // Quota changes, snapshot finalization and upload admissions serialize on the root row.
    let sql = tx.locking_sql(
        "SELECT CAST(name AS TEXT) FROM orgs WHERE id = $1 AND parent_id IS NULL",
        "SELECT CAST(name AS TEXT) FROM orgs WHERE id = $1 AND parent_id IS NULL FOR NO KEY UPDATE",
    );
    let org_name = storage_query!(
        &mut *tx,
        sqlx::query_scalar(sql).bind(org_id),
        fetch_optional
    )?
    .ok_or(NotFound)?;
    let lock = tx.locking_sql("", " FOR SHARE");
    let sql = format!(
        "SELECT CAST(username AS TEXT), is_admin <> 0 FROM users
         WHERE id = $1 AND deleted_at = '' AND retired_at = ''{lock}"
    );
    let (actor_name, is_admin): (String, bool) = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(request.actor.id),
        fetch_optional
    )?
    .ok_or(Unauthorized)?;
    if !lock_account_credential(tx, request.actor.id, credential).await? {
        return Err(Unauthorized);
    }
    if !is_admin {
        return Err(Forbidden);
    }
    Ok(OrganizationResourceAdmin {
        org_id,
        org_name,
        actor_name,
    })
}

impl OrganizationResourceAdmin {
    async fn audit(
        &self,
        tx: &mut UploadTransaction,
        request: &CiRequestContext<'_>,
        action: &str,
        detail: serde_json::Value,
    ) -> Result<(), OrganizationResourceError> {
        storage_query!(
            tx,
            sqlx::query(
                "INSERT INTO audit_events
                    (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
                 VALUES ($1, $2, $3, $4, 'org', $5, $6, $7, $8, $9)"
            )
            .bind(now())
            .bind(request.actor.id)
            .bind(&self.actor_name)
            .bind(action)
            .bind(self.org_id)
            .bind(&self.org_name)
            .bind(request.ip)
            .bind(request.user_agent)
            .bind(detail.to_string()),
            execute
        )?;
        Ok(())
    }
}
