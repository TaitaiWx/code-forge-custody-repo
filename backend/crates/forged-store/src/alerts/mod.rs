mod delivery;
mod metrics;

pub use delivery::{AlertDelivery, AlertDeliveryPayload};
pub use metrics::AlertMetrics;

use anyhow::{Context, Result};
use chrono::{DateTime, TimeDelta, Utc};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    AccountCredential, LoginContext, Pool, StorageAdminError, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pull_requests::seconds,
    site_settings::lock_site_admin,
};

const RULE_FIELDS: &str = "id, name, metric, op, threshold, webhook_url, transformer, state,
    last_value, last_fired_at, last_recovered_at, enabled <> 0 AS enabled, created_at, updated_at,
    evaluation_revision";

#[derive(Serialize, sqlx::FromRow)]
pub struct AlertRule {
    pub id: i64,
    pub name: String,
    pub metric: String,
    pub op: String,
    pub threshold: f64,
    pub webhook_url: String,
    pub transformer: String,
    pub state: String,
    pub last_value: f64,
    #[serde(serialize_with = "seconds")]
    last_fired_at: String,
    #[serde(serialize_with = "seconds")]
    last_recovered_at: String,
    enabled: bool,
    #[serde(serialize_with = "seconds")]
    created_at: String,
    #[serde(serialize_with = "seconds")]
    updated_at: String,
    #[serde(skip)]
    evaluation_revision: i64,
}

#[derive(Default, Deserialize)]
#[serde(default)]
pub struct AlertInput {
    pub name: String,
    pub metric: String,
    pub op: String,
    pub threshold: f64,
    pub webhook_url: String,
    pub transformer: String,
    pub enabled: Option<bool>,
}

pub enum AlertChange {
    Upsert(AlertInput),
    Delete(i64),
}

impl Store {
    pub async fn acquire_alert_evaluator(&self, token: &str, at: DateTime<Utc>) -> Result<bool> {
        self.require_write_access()?;
        let expires = (at + TimeDelta::seconds(90)).timestamp_millis();
        let sql =
            "UPDATE alert_evaluator SET lease_token = $1, lease_until_ms = $2, engine = 'rust'
                   WHERE id = 1 AND (lease_token = $1 OR lease_until_ms <= $3) RETURNING id";
        macro_rules! lease {
            ($pool:ident) => {
                sqlx::query_scalar::<_, i64>(sql)
                    .bind(token)
                    .bind(expires)
                    .bind(at.timestamp_millis())
                    .fetch_optional($pool)
                    .await
            };
        }
        let held = match &self.pool {
            Pool::Sqlite(pool) => lease!(pool),
            Pool::Postgres(pool) => lease!(pool),
        }?;
        Ok(held.is_some())
    }

    pub async fn release_alert_evaluator(&self, token: &str) -> Result<()> {
        self.require_write_access()?;
        let sql = "UPDATE alert_evaluator SET lease_token = '', lease_until_ms = 0
                   WHERE id = 1 AND lease_token = $1";
        macro_rules! release {
            ($pool:ident) => {
                sqlx::query(sql)
                    .bind(token)
                    .execute($pool)
                    .await
                    .map(|_| ())
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => release!(pool),
            Pool::Postgres(pool) => release!(pool),
        }
        .context("release alert evaluator")
    }

    pub async fn alert_evaluation_engine(&self) -> Result<String> {
        let sql = "SELECT engine FROM alert_evaluator WHERE id = 1";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
            Pool::Postgres(pool) => sqlx::query_scalar(sql).fetch_one(pool).await,
        }
        .context("read alert evaluator engine")
    }

    /// Release alert queue ownership once the evaluator is idle and drained.
    pub async fn hand_off_alerts_to_go(&self) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        let lease_sql = tx.locking_sql(
            "SELECT lease_until_ms FROM alert_evaluator WHERE id = 1",
            "SELECT lease_until_ms FROM alert_evaluator WHERE id = 1 FOR UPDATE",
        );
        let expires: i64 = storage_query!(&mut tx, sqlx::query_scalar(lease_sql), fetch_one)?;
        let at = Utc::now().timestamp_millis();
        if expires > at {
            return Ok(false);
        }
        let sql = "UPDATE alert_evaluator SET engine = 'go', lease_token = '', lease_until_ms = 0
                   WHERE id = 1 AND NOT EXISTS (SELECT 1 FROM alert_deliveries)
                   RETURNING id";
        let row: Option<i64> = storage_query!(&mut tx, sqlx::query_scalar(sql), fetch_optional)?;
        tx.commit().await?;
        Ok(row.is_some())
    }

    pub async fn admin_alert_rules(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
    ) -> Result<Vec<AlertRule>, StorageAdminError> {
        let mut tx = self.begin_storage_admin_read(actor, credential).await?;
        let sql = format!("SELECT {RULE_FIELDS} FROM alerts ORDER BY name");
        let rules = storage_query!(&mut tx, sqlx::query_as(sqlx::AssertSqlSafe(sql)), fetch_all)?;
        tx.commit().await?;
        Ok(rules)
    }

    pub async fn admin_alert_rule(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
        id: i64,
    ) -> Result<Option<AlertRule>, StorageAdminError> {
        let mut tx = self.begin_storage_admin_read(actor, credential).await?;
        let sql = format!("SELECT {RULE_FIELDS} FROM alerts WHERE id = $1");
        let rule = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
            fetch_optional
        )?;
        tx.commit().await?;
        Ok(rule)
    }

    pub async fn change_alert_rule(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
        change: AlertChange,
        request: LoginContext<'_>,
    ) -> Result<Option<i64>, StorageAdminError> {
        let mut tx = self.begin_site_write_transaction().await?;
        let admin = lock_site_admin(&mut tx, actor, credential)
            .await?
            .ok_or(StorageAdminError::Forbidden)?;
        let at = now();
        let (id, name, action, detail) = match change {
            AlertChange::Upsert(input) => {
                let id = storage_query!(
                    &mut tx,
                    sqlx::query_scalar(
                        "INSERT INTO alerts (name, metric, op, threshold, webhook_url, transformer, enabled, created_at, updated_at)
                         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $8)
                         ON CONFLICT (name) DO UPDATE SET metric = excluded.metric, op = excluded.op,
                             threshold = excluded.threshold, webhook_url = excluded.webhook_url,
                             transformer = excluded.transformer, enabled = excluded.enabled, updated_at = excluded.updated_at
                         RETURNING id"
                    )
                    .bind(&input.name)
                    .bind(&input.metric)
                    .bind(&input.op)
                    .bind(input.threshold)
                    .bind(&input.webhook_url)
                    .bind(&input.transformer)
                    .bind(i64::from(input.enabled.unwrap_or(true)))
                    .bind(&at),
                    fetch_one
                )?;
                let detail =
                    json!({ "id": id, "metric": input.metric, "threshold": input.threshold });
                (id, input.name, "alert.upsert", detail.to_string())
            }
            AlertChange::Delete(id) => {
                let name = storage_query!(
                    &mut tx,
                    sqlx::query_scalar::<_, String>(
                        "DELETE FROM alerts WHERE id = $1 RETURNING name"
                    )
                    .bind(id),
                    fetch_optional
                )?;
                let Some(name) = name else { return Ok(None) };
                (id, name, "alert.delete", String::new())
            }
        };
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO audit_events
                 (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
                 VALUES ($1, $2, $3, $4, 'system', $5, $6, $7, $8, $9)"
            )
            .bind(at).bind(actor).bind(admin).bind(action).bind(id).bind(name)
            .bind(request.ip).bind(request.user_agent).bind(detail),
            execute
        )?;
        tx.commit().await?;
        Ok(Some(id))
    }

    pub async fn enabled_alert_rules(&self) -> Result<Vec<AlertRule>> {
        let sql = format!("SELECT {RULE_FIELDS} FROM alerts WHERE enabled <> 0 ORDER BY id");
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .fetch_all(pool)
                    .await
            }
        }
        .context("list enabled alert rules")
    }

    pub async fn evaluate_alert(
        &self,
        evaluator: &str,
        rule: &AlertRule,
        value: f64,
        at: DateTime<Utc>,
    ) -> Result<()> {
        let breached = match rule.op.as_str() {
            ">" => value > rule.threshold,
            "<" => value < rule.threshold,
            _ => return Ok(()),
        };
        let state = if breached { "firing" } else { "ok" };
        let timestamp = at.to_rfc3339_opts(chrono::SecondsFormat::Nanos, true);
        let mut tx = self.begin_storage_transaction().await?;
        let current_evaluator = "SELECT id FROM alert_evaluator
                                 WHERE id = 1 AND lease_token = $1 AND lease_until_ms > $2";
        let sql = format!("{current_evaluator}{}", tx.locking_sql("", " FOR SHARE"));
        let lease: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(evaluator)
                .bind(Utc::now().timestamp_millis()),
            fetch_optional
        )?;
        if lease.is_none() {
            return Ok(());
        }
        let updated: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE alerts SET last_value = $1, updated_at = $2,
                     last_fired_at = CASE WHEN state <> $3 AND $3 = 'firing' THEN $2 ELSE last_fired_at END,
                     last_recovered_at = CASE WHEN state <> $3 AND $3 = 'ok' THEN $2 ELSE last_recovered_at END,
                     state = $3, evaluation_revision = evaluation_revision + 1
                 WHERE id = $4 AND enabled <> 0 AND evaluation_revision = $5 RETURNING id"
            )
            .bind(value).bind(&timestamp).bind(state).bind(rule.id).bind(rule.evaluation_revision),
            fetch_optional
        )?;
        if updated.is_some() && state != rule.state {
            storage_query!(
                &mut tx,
                sqlx::query(
                    "INSERT INTO alert_deliveries (alert_id, state, value, fired_at, available_at_ms)
                     VALUES ($1, $2, $3, $4, $5)"
                )
                .bind(rule.id).bind(state).bind(value).bind(timestamp).bind(at.timestamp_millis()),
                execute
            )?;
        }
        tx.commit().await.context("commit alert evaluation")
    }
}
