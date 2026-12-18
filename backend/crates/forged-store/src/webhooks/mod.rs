mod management;

pub use management::{
    NewRepositoryWebhook, RepositoryWebhook, RepositoryWebhookDelivery, WebhookManagementError,
};

use crate::{
    Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    push_effects::{subscribes, webhook_body},
};
use anyhow::{Context, Result, anyhow};
use jiff::{SignedDuration, Timestamp};

const DELIVERY_LEASE: SignedDuration = SignedDuration::from_secs(30);

#[derive(sqlx::FromRow)]
pub struct WebhookDelivery {
    pub id: i64,
    pub webhook_id: i64,
    pub repo_id: i64,
    pub event: String,
    pub payload: String,
    pub attempts: i64,
    pub attempt_max: i64,
    lease_token: String,
}

#[derive(sqlx::FromRow)]
pub struct DeliveryWebhook {
    pub url: String,
    pub secret: String,
    pub active: bool,
    pub transformer: String,
}

macro_rules! delivery_query {
    ($store:expr, $query:expr, execute) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).execute(pool).await.map(|r| r.rows_affected()),
            Pool::Postgres(pool) => ($query).execute(pool).await.map(|r| r.rows_affected()),
        }
    };
    ($store:expr, $query:expr, $fetch:ident) => {
        match &$store.pool {
            Pool::Sqlite(pool) => ($query).$fetch(pool).await,
            Pool::Postgres(pool) => ($query).$fetch(pool).await,
        }
    };
}

pub(crate) const ACTIVE_SUBSCRIPTIONS: &str =
    "SELECT id, events FROM webhooks WHERE repo_id = $1 AND active <> 0 ORDER BY id";

/// Persists deliveries alongside the change that emitted them.
pub(crate) async fn enqueue_webhooks_in_transaction(
    tx: &mut UploadTransaction,
    repo_id: i64,
    event: &str,
    payload: &impl serde::Serialize,
) -> Result<()> {
    enqueue_event(tx, repo_id, event, payload, None).await
}

pub(crate) async fn enqueue_event(
    tx: &mut UploadTransaction,
    repo_id: i64,
    event: &str,
    payload: &impl serde::Serialize,
    receipt: Option<(&str, Timestamp)>,
) -> Result<()> {
    let hooks = subscriptions(tx, repo_id).await?;
    enqueue_subscriptions(tx, repo_id, event, payload, &hooks, receipt).await
}

pub(crate) async fn subscriptions(
    tx: &mut UploadTransaction,
    repo_id: i64,
) -> Result<Vec<(i64, String)>> {
    let lock = tx.locking_sql("", " FOR SHARE");
    let hooks: Vec<(i64, String)> = storage_query!(
        &mut *tx,
        sqlx::query_as(sqlx::AssertSqlSafe(format!("{ACTIVE_SUBSCRIPTIONS}{lock}"))).bind(repo_id),
        fetch_all
    )
    .context("load repository webhook subscriptions")?;
    Ok(hooks)
}

pub(crate) async fn enqueue_subscriptions(
    tx: &mut UploadTransaction,
    repo_id: i64,
    event: &str,
    payload: &impl serde::Serialize,
    hooks: &[(i64, String)],
    receipt: Option<(&str, Timestamp)>,
) -> Result<()> {
    if hooks.is_empty() {
        return Ok(());
    }
    let at = Timestamp::now();
    let body = webhook_body(event, payload, receipt.map_or(at, |(_, ts)| ts))?;
    let created = fixed_utc(at);
    for (hook_id, subscriptions) in hooks {
        if !subscribes(subscriptions, event) {
            continue;
        }
        storage_query!(
            &mut *tx,
            sqlx::query(
                "INSERT INTO webhook_deliveries (webhook_id, repo_id, event, payload, status,
                         attempts, attempt_max, next_run_at, created_at, push_event_key)
                 VALUES ($1, $2, $3, $4, 'pending', 0, 5, $5, $5, $6)
                 ON CONFLICT(webhook_id, push_event_key) DO NOTHING"
            )
            .bind(hook_id)
            .bind(repo_id)
            .bind(event)
            .bind(&body)
            .bind(&created)
            .bind(receipt.map(|(key, _)| key)),
            execute
        )
        .with_context(|| format!("enqueue {event} webhook {hook_id}"))?;
    }
    Ok(())
}

impl Store {
    /// Claims due deliveries atomically. Any worker may reclaim an expired lease.
    pub async fn claim_webhook_deliveries(
        &self,
        at: Timestamp,
        limit: i64,
    ) -> Result<Vec<WebhookDelivery>> {
        if limit <= 0 {
            return Ok(Vec::new());
        }
        self.require_write_access()?;
        let mut random = [0_u8; 16];
        getrandom::fill(&mut random).map_err(|err| anyhow!("create webhook lease token: {err}"))?;
        let token = hex::encode(random);
        let lock = match &self.pool {
            Pool::Sqlite(_) => "",
            Pool::Postgres(_) => " FOR UPDATE SKIP LOCKED",
        };
        let sql = format!(
            "UPDATE webhook_deliveries SET lease_token = $1, lease_until_ms = $2
             WHERE id IN (
                 SELECT id FROM webhook_deliveries
                 WHERE status = 'pending' AND next_run_at <= $3 AND lease_until_ms <= $4
                 ORDER BY next_run_at, id LIMIT $5{lock}
             )
             RETURNING id, webhook_id, repo_id, event, payload, attempts, attempt_max, lease_token"
        );
        delivery_query!(
            self,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(&token)
                .bind((at + DELIVERY_LEASE).as_millisecond())
                .bind(fixed_utc(at))
                .bind(at.as_millisecond())
                .bind(limit),
            fetch_all
        )
        .context("claim due webhook deliveries")
    }

    /// Reloads a webhook's current settings just before delivery.
    pub async fn lookup_delivery_webhook(
        &self,
        delivery: &WebhookDelivery,
    ) -> Result<Option<DeliveryWebhook>> {
        delivery_query!(
            self,
            sqlx::query_as(
                "SELECT h.url, h.secret, h.active <> 0 AS active,
                        COALESCE(NULLIF(h.transformer, ''), 'raw') AS transformer
                 FROM webhook_deliveries d JOIN webhooks h
                      ON h.id = d.webhook_id AND h.repo_id = d.repo_id
                 JOIN repos r ON r.id = h.repo_id AND r.deleted_at = ''
                 WHERE d.id = $1 AND d.webhook_id = $2 AND d.repo_id = $3
                   AND d.status = 'pending' AND d.lease_token = $4"
            )
            .bind(delivery.id)
            .bind(delivery.webhook_id)
            .bind(delivery.repo_id)
            .bind(&delivery.lease_token),
            fetch_optional
        )
        .context("load claimed webhook configuration")
    }

    /// Completes the current lease or releases it to retry. A stale claim returns false.
    pub async fn complete_webhook_delivery(
        &self,
        delivery: &WebhookDelivery,
        status: i64,
        message: &str,
        retry_at: Option<Timestamp>,
    ) -> Result<bool> {
        self.require_write_access()?;
        let (state, finished_at, next_run_at) = match retry_at {
            Some(at) => ("pending", None, Some(fixed_utc(at))),
            None => (
                if message.is_empty() {
                    "success"
                } else {
                    "failed"
                },
                Some(now()),
                None,
            ),
        };
        let message = truncate_error(message);
        let updated = delivery_query!(
            self,
            sqlx::query(
                "UPDATE webhook_deliveries SET status = $1, last_status = $2, last_error = $3,
                    attempts = attempts + 1, finished_at = $4, next_run_at = COALESCE($5, next_run_at),
                    lease_token = '', lease_until_ms = 0
                 WHERE id = $6 AND status = 'pending' AND lease_token = $7 AND lease_token <> ''"
            )
            .bind(state)
            .bind(status)
            .bind(message.as_ref())
            .bind(finished_at.as_deref())
            .bind(next_run_at.as_deref())
            .bind(delivery.id)
            .bind(&delivery.lease_token),
            execute
        )
        .context("complete claimed webhook delivery")?;
        if updated == 0 {
            return Ok(false);
        }

        // Commit the delivery result before applying the best-effort webhook
        // summary update.
        let _ = delivery_query!(
            self,
            sqlx::query(
                "UPDATE webhooks SET last_status = $1, last_at = $2 WHERE id = $3 AND repo_id = $4"
            )
            .bind(status)
            .bind(now())
            .bind(delivery.webhook_id)
            .bind(delivery.repo_id),
            execute
        );
        Ok(true)
    }

    /// Removes completed deliveries before the retention cutoff.
    pub async fn prune_webhook_deliveries(&self, cutoff: Timestamp) -> Result<u64> {
        self.require_write_access()?;
        delivery_query!(
            self,
            sqlx::query(
                "DELETE FROM webhook_deliveries WHERE status <> 'pending'
                    AND COALESCE(finished_at, created_at) < $1"
            )
            .bind(fixed_utc(cutoff)),
            execute
        )
        .context("prune completed webhook deliveries")
    }
}

fn fixed_utc(at: Timestamp) -> String {
    format!("{at:.9}")
}

fn truncate_error(message: &str) -> std::borrow::Cow<'_, str> {
    const MAX_BYTES: usize = 500;
    let message = message.trim();
    if message.len() <= MAX_BYTES {
        return message.into();
    }
    let mut end = MAX_BYTES;
    while !message.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}…", &message[..end]).into()
}
