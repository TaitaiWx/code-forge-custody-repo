use anyhow::{Context, Result};
use chrono::{TimeDelta, Utc};

use crate::{Pool, Store, catalog::now, runner_lease::DISPATCHABLE_RUNNER_PIPELINE};

pub struct AlertMetrics {
    queued_pipelines: i64,
    active_jobs: i64,
    pending_webhooks: i64,
    rejected_pushes: i64,
}

impl AlertMetrics {
    pub fn value(&self, name: &str) -> Option<f64> {
        match name {
            "ci_queue_depth" => Some(self.queued_pipelines),
            "ci_active_jobs" => Some(self.active_jobs),
            "webhook_pending" => Some(self.pending_webhooks),
            "failed_pushes_5m" => Some(self.rejected_pushes),
            _ => None,
        }
        .map(|value| value as f64)
    }
}

impl Store {
    pub async fn alert_metrics(&self) -> Result<AlertMetrics> {
        let at = Utc::now();
        let cutoff = (at - TimeDelta::minutes(5))
            .format("%Y-%m-%dT%H:%M:%S")
            .to_string();
        let sql = format!(
            "SELECT
                (SELECT COUNT(*) FROM jobs j
                 JOIN pipelines p ON p.id = j.pipeline_id JOIN repos r ON r.id = p.repo_id
                 WHERE r.deleted_at = '' AND {DISPATCHABLE_RUNNER_PIPELINE}
                   AND j.status = 'running' AND j.runner_lease_until > $1),
                (SELECT COUNT(*) FROM webhook_deliveries WHERE status = 'pending'),
                (SELECT COUNT(*) FROM audit_events WHERE action = 'push.rejected' AND ts >= $2)"
        );
        let extra = async {
            macro_rules! fetch {
                ($pool:ident) => {
                    sqlx::query_as::<_, (i64, i64, i64)>(sqlx::AssertSqlSafe(sql))
                        .bind(at.timestamp_millis())
                        .bind(&cutoff)
                        .fetch_one($pool)
                        .await
                };
            }
            match &self.pool {
                Pool::Sqlite(pool) => fetch!(pool),
                Pool::Postgres(pool) => fetch!(pool),
            }
            .context("read alert metric counts")
        };
        let (base, (active_jobs, pending_webhooks, rejected_pushes)) =
            tokio::try_join!(self.metric_counts(), extra)?;
        Ok(AlertMetrics {
            queued_pipelines: base.queued_pipelines,
            active_jobs,
            pending_webhooks,
            rejected_pushes,
        })
    }

    pub async fn record_rejected_push(&self, repository: i64, actor: i64) -> Result<()> {
        self.require_write_access()?;
        let sql = "INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id, target_name)
                   SELECT $1, a.id, CAST(a.username AS TEXT), 'push.rejected', 'repo', r.id,
                          CAST(COALESCE(o.name, owner.username) AS TEXT) || '/' || r.name
                   FROM repos r JOIN users owner ON owner.id = r.owner_id
                   LEFT JOIN orgs o ON o.id = r.org_id JOIN users a ON a.id = $3
                   WHERE r.id = $2";
        let at = now();
        macro_rules! insert {
            ($pool:ident) => {
                sqlx::query(sql)
                    .bind(at)
                    .bind(repository)
                    .bind(actor)
                    .execute($pool)
                    .await
                    .map(|_| ())
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => insert!(pool),
            Pool::Postgres(pool) => insert!(pool),
        }
        .context("record rejected push")
    }
}
