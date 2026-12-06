use anyhow::{Context, Result};
use chrono::{DateTime, Utc};
use futures_util::stream::BoxStream;
use serde::Serialize;

use crate::{AuditEvent, Pool, Store};

#[derive(Default)]
pub struct AuditFilters<'a> {
    pub action: Option<&'a str>,
    pub actor_id: Option<i64>,
    pub target_type: Option<&'a str>,
    pub target_id: Option<i64>,
    pub since: Option<DateTime<Utc>>,
    pub until: Option<DateTime<Utc>>,
    pub cursor: Option<i64>,
    pub limit: i64,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct AdminAuditEvent {
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub event: AuditEvent,
    pub actor_id: i64,
    pub target_name: String,
    pub user_agent: String,
}

#[derive(sqlx::FromRow)]
pub struct ActivityExportRow {
    pub id: i64,
    pub repo_id: Option<i64>,
    pub actor_name: String,
    pub kind: String,
    pub payload: String,
    pub created_at: String,
}

impl Store {
    pub async fn record_system_audit(
        &self,
        actor: &crate::Identity,
        request: crate::LoginContext<'_>,
        action: &str,
        target_name: &str,
        detail: Option<&serde_json::Value>,
    ) -> anyhow::Result<()> {
        use crate::lfs_write::{UploadTransaction, storage_query};

        let mut tx = self.begin_storage_transaction().await?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO audit_events
                 (ts, actor_id, actor_name, action, target_type, target_name, ip, user_agent, detail)
                 VALUES ($1, $2, $3, $4, 'system', $5, $6, $7, $8)"
            )
            .bind(crate::catalog::now())
            .bind(actor.id)
            .bind(&actor.username)
            .bind(action)
            .bind(target_name)
            .bind(request.ip)
            .bind(request.user_agent)
            .bind(detail.map_or_else(String::new, serde_json::Value::to_string)),
            execute
        )?;
        tx.commit().await.context("commit system audit event")
    }

    pub async fn audit_events(
        &self,
        action: Option<&str>,
        since: Option<DateTime<Utc>>,
        limit: i64,
    ) -> Result<Vec<AuditEvent>> {
        Ok(self
            .list_admin_audit(AuditFilters {
                action,
                since,
                limit,
                ..AuditFilters::default()
            })
            .await?
            .into_iter()
            .map(|row| row.event)
            .collect())
    }

    pub async fn list_admin_audit(
        &self,
        filters: AuditFilters<'_>,
    ) -> Result<Vec<AdminAuditEvent>> {
        let since = filters.since.map(time_bounds);
        let until = filters.until.map(time_bounds);
        let limit = if (1..=500).contains(&filters.limit) {
            filters.limit
        } else {
            100
        };
        macro_rules! fetch {
            ($pool:ident) => {{
                let mut query = sqlx::QueryBuilder::new("SELECT id, ts, COALESCE(actor_id, 0) AS actor_id,
                    actor_name, action, target_type, target_id, target_name, ip, user_agent, detail
                    FROM audit_events WHERE 1 = 1");
                if let Some(action) = filters.action { query.push(" AND action = ").push_bind(action); }
                if let Some(id) = filters.actor_id { query.push(" AND actor_id = ").push_bind(id); }
                if let Some(kind) = filters.target_type { query.push(" AND target_type = ").push_bind(kind); }
                if let Some(id) = filters.target_id { query.push(" AND target_id = ").push_bind(id); }
                if let Some((second, exact)) = &since {
                    query.push(" AND ts >= ").push_bind(second.as_str())
                        .push(" AND rtrim(ts, 'Z') >= ").push_bind(exact.as_str());
                }
                if let Some((second, exact)) = &until {
                    query.push(" AND ts < ").push_bind(format!("{second}ZZ"))
                        .push(" AND rtrim(ts, 'Z') < ").push_bind(exact.as_str());
                }
                if let Some(cursor) = filters.cursor { query.push(" AND id < ").push_bind(cursor); }
                query.push(" ORDER BY id DESC LIMIT ").push_bind(limit);
                query.build_query_as::<AdminAuditEvent>().fetch_all($pool).await
            }};
        }
        match &self.pool {
            Pool::Sqlite(pool) => fetch!(pool),
            Pool::Postgres(pool) => fetch!(pool),
        }
        .context("list audit events")
    }

    pub fn export_activity(&self) -> BoxStream<'_, sqlx::Result<ActivityExportRow>> {
        // Activity export includes private projects and deactivated actors, as
        // in the existing admin-only CSV. Public activity uses scoped queries.
        let sql = "SELECT a.id, a.repo_id, COALESCE(CAST(u.username AS TEXT), '') AS actor_name,
            a.kind, a.payload, a.created_at FROM activity_log a LEFT JOIN users u ON u.id = a.actor_id
            ORDER BY a.created_at, a.id";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(sql).fetch(pool),
            Pool::Postgres(pool) => sqlx::query_as(sql).fetch(pool),
        }
    }
}

fn time_bounds(at: DateTime<Utc>) -> (String, String) {
    let second = at.format("%Y-%m-%dT%H:%M:%S").to_string();
    let timestamp = at.format("%Y-%m-%dT%H:%M:%S%.9f").to_string();
    let exact = timestamp
        .trim_end_matches('0')
        .trim_end_matches('.')
        .to_owned();
    (second, exact)
}
