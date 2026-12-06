mod metrics;

pub use metrics::{AuditSinkMetrics, DatabaseMetrics, MetricCounts};

use chrono::{SecondsFormat, Utc};
use serde::Serialize;

use crate::{
    AccountCredential, RUNNER_HEARTBEAT_GRACE, StorageAdminError, Store,
    lfs_write::{UploadTransaction, storage_query},
    runner_lease::DISPATCHABLE_RUNNER_PIPELINE,
};

#[derive(Clone, Serialize, sqlx::FromRow)]
pub struct SystemStorageUsage {
    pub db_size_bytes: Option<i64>,
    pub repos_bytes: i64,
    pub assets_bytes: i64,
    pub artifacts_bytes: i64,
}

#[derive(Clone, Serialize, sqlx::FromRow)]
pub struct SystemRepositorySize {
    pub owner: String,
    pub name: String,
    pub bytes: i64,
}

#[derive(Clone, Serialize)]
pub struct SystemRepositorySizes {
    pub top_repos: Vec<SystemRepositorySize>,
    pub refreshed_at: String,
    pub cache_ttl_secs: u64,
}

#[derive(Serialize)]
pub struct SystemRunnerQueue {
    runtime: &'static str,
    queue_depth: i64,
    running_jobs: i64,
    online_runners: i64,
}

#[derive(Serialize)]
pub struct SystemWebhookQueue {
    pending: i64,
    recent_failed: i64,
}

#[derive(Serialize)]
pub struct SystemImportQueue {
    active: i64,
}

#[derive(Serialize)]
pub struct SystemQueues {
    ci: SystemRunnerQueue,
    webhooks: SystemWebhookQueue,
    imports: SystemImportQueue,
}

impl Store {
    pub async fn system_storage_usage(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
    ) -> Result<SystemStorageUsage, StorageAdminError> {
        let mut tx = self.begin_storage_admin_read(actor, credential).await?;
        let database_size = tx.locking_sql(
            "CAST(NULL AS BIGINT)",
            "CASE WHEN has_database_privilege(current_database(), 'CONNECT')
                  THEN pg_database_size(current_database()) END",
        );
        // Trash still occupies storage. Count its retained bytes until the
        // regular cleanup jobs remove the associated records.
        let sql = format!(
            "SELECT {database_size} AS db_size_bytes,
              CAST(COALESCE((SELECT SUM(size_bytes) FROM repos), 0) AS BIGINT) AS repos_bytes,
              CAST(COALESCE((SELECT SUM(size_bytes) FROM release_assets), 0) AS BIGINT) AS assets_bytes,
              CAST(COALESCE((SELECT SUM(size_bytes) FROM ci_artifacts), 0) AS BIGINT) AS artifacts_bytes"
        );
        let usage = storage_query!(&mut tx, sqlx::query_as(sqlx::AssertSqlSafe(sql)), fetch_one)?;
        tx.commit().await?;
        Ok(usage)
    }

    pub async fn system_repository_sizes(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
    ) -> Result<SystemRepositorySizes, StorageAdminError> {
        let mut tx = self.begin_storage_admin_read(actor, credential).await?;
        let top_repos = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT CAST(COALESCE(o.name, u.username) AS TEXT) AS owner,
                        r.name, r.size_bytes AS bytes
                 FROM repos r JOIN users u ON u.id = r.owner_id LEFT JOIN orgs o ON o.id = r.org_id
                 WHERE r.deleted_at = '' ORDER BY r.size_bytes DESC, r.id LIMIT 25"
            ),
            fetch_all
        )?;
        let measured: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT finished_at FROM storage_jobs WHERE kind = 'repo_size' AND status = 'ok'
                   AND finished_at <> '' ORDER BY id DESC LIMIT 1"
            ),
            fetch_optional
        )?;
        tx.commit().await?;
        Ok(SystemRepositorySizes {
            top_repos,
            refreshed_at: measured.unwrap_or_else(crate::catalog::now),
            cache_ttl_secs: 30,
        })
    }

    pub async fn system_queues(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
    ) -> Result<SystemQueues, StorageAdminError> {
        let mut tx = self.begin_storage_admin_read(actor, credential).await?;
        let cutoff =
            (Utc::now() - RUNNER_HEARTBEAT_GRACE).to_rfc3339_opts(SecondsFormat::Nanos, true);
        let sql = format!(
            "SELECT
               COUNT(CASE WHEN j.status IN ('queued-external', 'queued-local', 'queued-shell') THEN 1 END),
               COUNT(CASE WHEN j.status = 'running' THEN 1 END),
               (SELECT COUNT(*) FROM runners WHERE rtrim(last_seen, 'Z') > $1
                    AND COALESCE(disabled_reason, '') = ''),
               (SELECT COUNT(*) FROM webhooks WHERE active = 1),
               (SELECT COUNT(*) FROM webhooks WHERE active = 1 AND last_status >= 400),
               (SELECT COUNT(*) FROM imports WHERE status IN ('pending', 'running'))
             FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id JOIN repos r ON r.id = p.repo_id
             WHERE r.deleted_at = '' AND {DISPATCHABLE_RUNNER_PIPELINE}
                AND j.status IN ('running', 'queued-external', 'queued-local', 'queued-shell')"
        );
        let (queued, running, online, webhooks, failed, imports) = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(cutoff.trim_end_matches('Z')),
            fetch_one
        )?;
        tx.commit().await?;
        Ok(SystemQueues {
            ci: SystemRunnerQueue {
                runtime: "rust",
                queue_depth: queued,
                running_jobs: running,
                online_runners: online,
            },
            webhooks: SystemWebhookQueue {
                pending: webhooks,
                recent_failed: failed,
            },
            imports: SystemImportQueue { active: imports },
        })
    }
}
