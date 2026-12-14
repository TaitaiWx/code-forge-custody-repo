use anyhow::{Context, Result, anyhow};
use jiff::{SignedDuration, Timestamp};

use crate::{Pool, Store};

const LEASE: SignedDuration = SignedDuration::from_secs(45);

#[derive(sqlx::FromRow)]
pub struct AlertDelivery {
    pub id: i64,
    pub attempts: i64,
    lease_token: String,
}

#[derive(sqlx::FromRow)]
pub struct AlertDeliveryPayload {
    pub name: String,
    pub metric: String,
    pub op: String,
    pub threshold: f64,
    pub webhook_url: String,
    pub transformer: String,
    pub state: String,
    pub value: f64,
    pub fired_at: String,
}

impl Store {
    pub async fn claim_alert_deliveries(
        &self,
        at: Timestamp,
        limit: i64,
    ) -> Result<Vec<AlertDelivery>> {
        self.require_write_access()?;
        let mut random = [0u8; 16];
        getrandom::fill(&mut random)
            .map_err(|error| anyhow!("create alert delivery lease: {error}"))?;
        let token = hex::encode(random);
        let lock = match &self.pool {
            Pool::Sqlite(_) => "",
            Pool::Postgres(_) => " FOR UPDATE OF d SKIP LOCKED",
        };
        // The oldest outstanding transition for each rule must finish first.
        let sql = format!(
            "UPDATE alert_deliveries SET lease_token = $1, lease_until_ms = $2, attempts = attempts + 1
             WHERE id IN (
                 SELECT d.id FROM alert_deliveries d WHERE d.available_at_ms <= $3 AND d.lease_until_ms <= $3
                 AND NOT EXISTS (SELECT 1 FROM alert_deliveries older
                                 WHERE older.alert_id = d.alert_id AND older.id < d.id)
                 ORDER BY d.available_at_ms, d.id LIMIT $4{lock}
             ) RETURNING id, attempts, lease_token"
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
        .context("claim pending alert deliveries")
    }

    pub async fn alert_delivery_payload(
        &self,
        delivery: &AlertDelivery,
    ) -> Result<Option<AlertDeliveryPayload>> {
        let sql = "SELECT a.name, a.metric, a.op, a.threshold, a.webhook_url, a.transformer,
                          d.state, d.value, d.fired_at
                   FROM alert_deliveries d JOIN alerts a ON a.id = d.alert_id
                   WHERE d.id = $1 AND d.lease_token = $2 AND d.lease_until_ms > $3 AND a.enabled <> 0";
        let at = Timestamp::now().as_millisecond();
        macro_rules! fetch {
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
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("load current alert delivery")
    }

    pub async fn alert_delivery_current(&self, delivery: &AlertDelivery) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM alert_deliveries
                   WHERE id = $1 AND lease_token = $2 AND lease_until_ms > $3)";
        let now = Timestamp::now().as_millisecond();
        macro_rules! current {
            ($pool:ident) => {
                sqlx::query_scalar(sql)
                    .bind(delivery.id)
                    .bind(&delivery.lease_token)
                    .bind(now)
                    .fetch_one($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => current!(pool),
            Pool::Postgres(pool) => current!(pool),
        }
        .context("recheck alert delivery lease")
    }

    pub async fn complete_alert_delivery(
        &self,
        delivery: &AlertDelivery,
        retry_at: Option<Timestamp>,
    ) -> Result<()> {
        self.require_write_access()?;
        macro_rules! complete {
            ($pool:ident) => {
                match retry_at {
                    Some(at) => sqlx::query(
                        "UPDATE alert_deliveries SET available_at_ms = $3, lease_until_ms = 0, lease_token = ''
                         WHERE id = $1 AND lease_token = $2",
                    )
                    .bind(delivery.id)
                    .bind(&delivery.lease_token)
                    .bind(at.as_millisecond())
                    .execute($pool)
                    .await
                    .map(|_| ()),
                    None => sqlx::query("DELETE FROM alert_deliveries WHERE id = $1 AND lease_token = $2")
                        .bind(delivery.id)
                        .bind(&delivery.lease_token)
                        .execute($pool)
                        .await
                        .map(|_| ()),
                }
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => complete!(pool),
            Pool::Postgres(pool) => complete!(pool),
        }
        .context("save alert delivery result")
    }
}
