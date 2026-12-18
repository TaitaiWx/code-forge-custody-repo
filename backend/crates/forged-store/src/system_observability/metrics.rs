use anyhow::{Context, Result};
use jiff::Timestamp;

use crate::{Pool, RUNNER_HEARTBEAT_GRACE, Store, runner_lease::DISPATCHABLE_RUNNER_PIPELINE};

pub struct DatabaseMetrics {
    pub pool_limit: u32,
    pub pool_size: u32,
    pub pool_idle: usize,
    pub counts: MetricCounts,
    pub audit_sinks: Vec<AuditSinkMetrics>,
}

#[derive(sqlx::FromRow)]
pub struct MetricCounts {
    pub users: i64,
    pub repositories: i64,
    pub sessions: i64,
    pub failed_webhooks: i64,
    pub queued_pipelines: i64,
    pub queued_local_jobs: i64,
    pub active_jobs: i64,
    pub queued_external_jobs: i64,
    pub online_external_runners: i64,
}

#[derive(sqlx::FromRow, serde::Serialize)]
pub struct AuditSinkMetrics {
    pub id: i64,
    pub kind: String,
    pub last_ok_at: String,
    pub last_err_at: String,
}

impl Store {
    /// Aggregate deployment metrics without reading credentials or tenant details.
    pub async fn database_metrics(&self) -> Result<DatabaseMetrics> {
        let (counts, audit_sinks) =
            tokio::try_join!(self.metric_counts(), self.audit_sink_metrics())?;
        let (pool_limit, pool_size, pool_idle) = self.database_pool_usage();
        Ok(DatabaseMetrics {
            pool_limit,
            pool_size,
            pool_idle,
            counts,
            audit_sinks,
        })
    }

    pub fn database_pool_usage(&self) -> (u32, u32, usize) {
        match &self.pool {
            Pool::Sqlite(pool) => (
                pool.options().get_max_connections(),
                pool.size(),
                pool.num_idle(),
            ),
            Pool::Postgres(pool) => pool.metrics(),
        }
    }

    pub(crate) async fn metric_counts(&self) -> Result<MetricCounts> {
        self.metric_counts_at(Timestamp::now()).await
    }

    async fn metric_counts_at(&self, now: Timestamp) -> Result<MetricCounts> {
        let timestamp = now.strftime("%Y-%m-%dT%H:%M:%S%.9f").to_string();
        let cutoff = (now - RUNNER_HEARTBEAT_GRACE)
            .strftime("%Y-%m-%dT%H:%M:%S%.9f")
            .to_string();
        let sql = format!(
            "SELECT
               (SELECT COUNT(*) FROM users) AS users,
               (SELECT COUNT(*) FROM repos) AS repositories,
               (SELECT COUNT(*) FROM sessions WHERE rtrim(expires_at, 'Z') > $1) AS sessions,
               (SELECT COUNT(*) FROM webhook_deliveries WHERE status = 'failed') AS failed_webhooks,
               (SELECT COUNT(*) FROM pipelines p JOIN repos r ON r.id = p.repo_id
                WHERE r.deleted_at = '' AND {DISPATCHABLE_RUNNER_PIPELINE}
                   AND ((p.dispatch_until = 0 AND p.dispatch_ready = 1)
                     OR (p.dispatch_until > 0 AND p.dispatch_until <= $2))) AS queued_pipelines,
               COUNT(CASE WHEN j.status IN ('queued-local', 'queued-shell') THEN 1 END) AS queued_local_jobs,
               COUNT(CASE WHEN j.status = 'running'
                           AND j.runner_lease_until > $2 THEN 1 END) AS active_jobs,
               COUNT(CASE WHEN j.status = 'queued-external' THEN 1 END) AS queued_external_jobs,
               (SELECT COUNT(*) FROM runners WHERE executor = 'external'
                  AND rtrim(last_seen, 'Z') > $3
                  AND COALESCE(disabled_reason, '') = '') AS online_external_runners
             FROM jobs j JOIN pipelines p ON p.id = j.pipeline_id JOIN repos r ON r.id = p.repo_id
             WHERE r.deleted_at = '' AND {DISPATCHABLE_RUNNER_PIPELINE}
               AND j.status IN ('queued-local', 'queued-shell', 'queued-external', 'running')"
        );
        macro_rules! counts {
            ($pool:expr) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(&timestamp)
                    .bind(now.as_millisecond())
                    .bind(&cutoff)
                    .fetch_one($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => counts!(pool),
            Pool::Postgres(pool) => counts!(pool),
        }
        .context("read deployment metric counts")
    }

    pub async fn audit_sink_metrics(&self) -> Result<Vec<AuditSinkMetrics>> {
        let sql = "SELECT id, kind, last_ok_at, last_err_at
                   FROM audit_sinks WHERE enabled <> 0 ORDER BY id";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(sql).fetch_all(pool).await,
            Pool::Postgres(pool) => sqlx::query_as(sql).fetch_all(pool).await,
        }
        .context("read active audit sink metrics")
    }
}

#[cfg(test)]
mod tests {
    use jiff::{SignedDuration, Timestamp};

    use crate::{Access, Database, Pool, RUNNER_HEARTBEAT_GRACE, Store};

    #[tokio::test]
    async fn runner_online_metric_expires_heartbeats_and_excludes_disabled_or_managed_runners()
    -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = Store::open(
            &Database::Sqlite(dir.path().join("metrics.sqlite")),
            Access::ReadWrite,
        )
        .await?;
        store.migrate().await?;
        let Pool::Sqlite(pool) = &store.pool else {
            unreachable!("expected a SQLite store");
        };
        sqlx::raw_sql(
            "INSERT INTO runners(name, token_hash, executor, last_seen, disabled_reason, created_at) VALUES
                ('legacy external', 'external-token-hash', 'external', '2025-01-01T00:00:00Z', NULL, '2025-01-01T00:00:00Z'),
                ('disabled', 'revoked-token-hash', 'external', '2025-01-01T00:00:01.123456789Z', 'revoked', '2025-01-01T00:00:00Z'),
                ('managed', 'managed-token-hash', 'docker', '2025-01-01T00:00:01.123456789Z', NULL, '2025-01-01T00:00:00Z'),
                ('unseen', 'unseen-token-hash', 'external', NULL, NULL, '2025-01-01T00:00:00Z');",
        )
        .execute(pool)
        .await?;
        let heartbeat = "2025-01-01T00:00:00Z".parse::<Timestamp>()?;
        let grace = SignedDuration::try_from(RUNNER_HEARTBEAT_GRACE)?;
        let before_expiry = store
            .metric_counts_at(heartbeat + grace - SignedDuration::from_nanos(1))
            .await?;
        let expired = store.metric_counts_at(heartbeat + grace).await?;
        assert_eq!(before_expiry.online_external_runners, 1);
        assert_eq!(expired.online_external_runners, 0);
        Ok(())
    }
}
