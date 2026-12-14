use anyhow::{Context, Result, anyhow, ensure};
use jiff::{SignedDuration, Timestamp};

use crate::{
    AdminAuditEvent, Pool, Store,
    audit_sinks::AuditSinkConfig,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

const LEASE: SignedDuration = SignedDuration::from_secs(45);
const MAX_ATTEMPTS: i64 = 5;

#[derive(sqlx::FromRow)]
pub struct AuditDelivery {
    pub id: i64,
    pub sink_id: i64,
    attempts: i64,
    lease_token: String,
}

impl AuditDelivery {
    pub fn attempts_exhausted(&self) -> bool {
        self.attempts > MAX_ATTEMPTS
    }
}

#[derive(sqlx::FromRow)]
pub struct AuditDeliveryPayload {
    #[sqlx(flatten)]
    pub config: AuditSinkConfig,
    #[sqlx(flatten)]
    pub event: AdminAuditEvent,
}

pub enum AuditDeliveryOutcome<'a> {
    Skipped,
    Delivered,
    Rejected(&'a str),
    Retry(&'a str),
}

impl Store {
    pub async fn audit_delivery_engine(&self) -> Result<String> {
        let sql = "SELECT engine FROM audit_delivery_control WHERE id = 1";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
            Pool::Postgres(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
        }
        .context("read audit delivery engine")
    }

    pub async fn set_audit_delivery_engine(&self, engine: &str) -> Result<()> {
        self.require_write_access()?;
        ensure!(
            matches!(engine, "go" | "rust"),
            "invalid audit delivery engine"
        );
        let sql = "UPDATE audit_delivery_control SET engine = $1 WHERE id = 1 RETURNING id";
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar::<_, i64>(sql)
                    .bind(engine)
                    .fetch_one(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar::<_, i64>(sql)
                    .bind(engine)
                    .fetch_one(pool)
                    .await
            }
        }
        .context("choose audit delivery engine")?;
        Ok(())
    }

    pub async fn claim_audit_deliveries(
        &self,
        at: Timestamp,
        limit: i64,
    ) -> Result<Vec<AuditDelivery>> {
        self.require_write_access()?;
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random)
            .map_err(|error| anyhow!("create audit delivery lease: {error}"))?;
        let token = hex::encode(random);
        let lock = match &self.pool {
            Pool::Sqlite(_) => "",
            Pool::Postgres(_) => " FOR UPDATE SKIP LOCKED",
        };
        let sql = format!(
            "UPDATE audit_sink_deliveries SET lease_token = $1, lease_until_ms = $2, attempts = attempts + 1
             WHERE id IN (
                 SELECT id FROM audit_sink_deliveries
                 WHERE available_at_ms <= $3 AND lease_until_ms <= $3
                   AND (SELECT engine FROM audit_delivery_control WHERE id = 1) = 'rust'
                 ORDER BY available_at_ms, id LIMIT $4{lock}
             ) RETURNING id, sink_id, attempts, lease_token"
        );
        macro_rules! claim {
            ($pool:ident) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(&token)
                    .bind((at + LEASE).as_millisecond())
                    .bind(at.as_millisecond())
                    .bind(limit)
                    .fetch_all($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => claim!(pool),
            Pool::Postgres(pool) => claim!(pool),
        }
        .context("claim audit deliveries")
    }

    pub async fn audit_delivery_payload(
        &self,
        delivery: &AuditDelivery,
    ) -> Result<Option<AuditDeliveryPayload>> {
        let sql = "SELECT s.kind, s.target, (s.enabled <> 0) AS enabled, s.secret, s.filter,
            e.id, e.ts, COALESCE(e.actor_id, 0) AS actor_id, e.actor_name, e.action, e.target_type,
            e.target_id, e.target_name, e.ip, e.user_agent, e.detail
            FROM audit_sink_deliveries d JOIN audit_sinks s ON s.id = d.sink_id
            JOIN audit_events e ON e.id = d.event_id WHERE d.id = $1 AND d.lease_token = $2
              AND d.lease_until_ms > $3 AND s.enabled <> 0 AND d.generation = s.delivery_generation
              AND (SELECT engine FROM audit_delivery_control WHERE id = 1) = 'rust'";
        let at = Timestamp::now().as_millisecond();
        macro_rules! payload {
            ($pool:ident) => {
                sqlx::query_as(sql)
                    .bind(delivery.id)
                    .bind(&delivery.lease_token)
                    .bind(at)
                    .fetch_optional($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => payload!(pool),
            Pool::Postgres(pool) => payload!(pool),
        }
        .context("load audit delivery payload")
    }

    pub async fn complete_audit_delivery(
        &self,
        delivery: AuditDelivery,
        outcome: AuditDeliveryOutcome<'_>,
    ) -> Result<()> {
        self.require_write_access()?;
        let mut tx = match &self.pool {
            Pool::Sqlite(pool) => {
                UploadTransaction::Sqlite(pool.begin_with("BEGIN IMMEDIATE").await?)
            }
            Pool::Postgres(pool) => UploadTransaction::Postgres(pool.begin().await?),
        };
        // Settings edits take the sink lock before changing pending deliveries.
        let sql = tx.locking_sql(
            "SELECT id FROM audit_sinks WHERE id = $1",
            "SELECT id FROM audit_sinks WHERE id = $1 FOR NO KEY UPDATE",
        );
        let sink = storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(sql).bind(delivery.sink_id),
            fetch_optional
        )
        .context("lock audit sink")?;
        if sink.is_none() {
            return Ok(());
        }

        let at = Timestamp::now();
        let result = if matches!(outcome, AuditDeliveryOutcome::Retry(_)) && delivery.attempts < MAX_ATTEMPTS {
            let retry_at = (at + SignedDuration::from_secs(5 << (delivery.attempts - 1).clamp(0, 4))).as_millisecond();
            storage_query!(&mut tx, sqlx::query_scalar::<_, i64>(
                "UPDATE audit_sink_deliveries SET available_at_ms = $3, lease_until_ms = 0, lease_token = ''
                 WHERE id = $1 AND lease_token = $2 AND lease_until_ms > $4
                   AND (SELECT engine FROM audit_delivery_control WHERE id = 1) = 'rust' RETURNING id"
            ).bind(delivery.id).bind(&delivery.lease_token).bind(retry_at).bind(at.as_millisecond()), fetch_optional)
        } else {
            storage_query!(&mut tx, sqlx::query_scalar::<_, i64>(
                "DELETE FROM audit_sink_deliveries WHERE id = $1 AND lease_token = $2 AND lease_until_ms > $3
                   AND (SELECT engine FROM audit_delivery_control WHERE id = 1) = 'rust' RETURNING id"
            ).bind(delivery.id).bind(&delivery.lease_token).bind(at.as_millisecond()), fetch_optional)
        }.context("finish leased audit delivery")?;
        if result.is_some() {
            match outcome {
                AuditDeliveryOutcome::Skipped => {}
                AuditDeliveryOutcome::Delivered => {
                    storage_query!(&mut tx, sqlx::query(
                        "UPDATE audit_sinks SET last_ok_at = $2, last_err_msg = '' WHERE id = $1"
                    ).bind(delivery.sink_id).bind(now()), execute)
                    .context("record successful audit delivery")?;
                }
                AuditDeliveryOutcome::Rejected(message) | AuditDeliveryOutcome::Retry(message) => {
                    storage_query!(&mut tx, sqlx::query(
                        "UPDATE audit_sinks SET last_err_at = $2, last_err_msg = $3 WHERE id = $1"
                    ).bind(delivery.sink_id).bind(now()).bind(message), execute)
                    .context("record failed audit delivery")?;
                }
            }
        }
        tx.commit().await.context("commit audit delivery result")
    }
}
