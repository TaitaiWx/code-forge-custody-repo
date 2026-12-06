use std::path::PathBuf;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use url::Url;

use crate::{
    AccountCredential, LoginContext, Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    site_settings::lock_site_admin,
};

#[derive(Serialize, sqlx::FromRow)]
pub struct AuditSink {
    id: i64,
    #[serde(flatten)]
    #[sqlx(flatten)]
    config: AuditSinkConfig,
    created_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    last_ok_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    last_err_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    last_err_msg: String,
}

#[derive(Default, Serialize, sqlx::FromRow)]
pub struct AuditSinkConfig {
    kind: String,
    target: String,
    enabled: bool,
    #[serde(skip)]
    pub secret: String,
    filter: String,
}

#[derive(Default, Deserialize)]
pub struct AuditSinkPatch {
    kind: Option<String>,
    target: Option<String>,
    enabled: Option<bool>,
    secret: Option<String>,
    filter: Option<String>,
}

pub enum AuditDestination {
    File(PathBuf),
    Syslog { host: String, port: u16 },
    Webhook(Url),
}

pub enum AuditSinkChange {
    Create(AuditSinkPatch),
    Update(i64, AuditSinkPatch),
    Delete(i64),
}

pub enum AuditSinkError {
    Forbidden,
    Missing,
    Invalid,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for AuditSinkError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl AuditSinkConfig {
    pub fn accepts(&self, action: &str) -> bool {
        self.filter.trim().is_empty()
            || self
                .filter
                .split(',')
                .map(str::trim)
                .any(|prefix| !prefix.is_empty() && action.starts_with(prefix))
    }

    pub fn destination(&self) -> Result<AuditDestination> {
        ensure!(
            !self.target.is_empty() && !self.target.chars().any(char::is_control),
            "invalid audit sink target"
        );
        match self.kind.as_str() {
            "file" => Ok(AuditDestination::File(PathBuf::from(&self.target))),
            "syslog" => {
                let raw = self.target.strip_prefix("udp://").unwrap_or(&self.target);
                let address = Url::parse(&format!("udp://{raw}"))?;
                ensure!(
                    matches!(address.path(), "" | "/")
                        && address.query().is_none()
                        && address.fragment().is_none()
                        && address.username().is_empty()
                        && address.password().is_none(),
                    "invalid syslog address"
                );
                let host = address
                    .host_str()
                    .context("missing syslog host")?
                    .trim_matches(['[', ']']);
                let port = address.port().unwrap_or(514);
                ensure!(port > 0, "invalid syslog port");
                Ok(AuditDestination::Syslog {
                    host: host.into(),
                    port,
                })
            }
            "webhook" => {
                let url = Url::parse(&self.target)?;
                ensure!(
                    matches!(url.scheme(), "http" | "https")
                        && url.host().is_some()
                        && url.username().is_empty()
                        && url.password().is_none()
                        && url.fragment().is_none(),
                    "invalid audit webhook URL"
                );
                Ok(AuditDestination::Webhook(url))
            }
            _ => bail!("invalid audit sink kind"),
        }
    }

    fn with_patch(self, patch: AuditSinkPatch) -> Result<Self, AuditSinkError> {
        let updated = Self {
            kind: patch.kind.unwrap_or(self.kind),
            target: patch.target.unwrap_or(self.target),
            enabled: patch.enabled.unwrap_or(self.enabled),
            secret: patch.secret.unwrap_or(self.secret),
            filter: patch.filter.unwrap_or(self.filter),
        };
        if updated.target.len() > 4096
            || updated.filter.len() > 4096
            || updated.secret.len() > 4096
            || [&updated.target, &updated.secret, &updated.filter]
                .iter()
                .any(|value| value.contains('\0'))
            || updated.destination().is_err()
        {
            return Err(AuditSinkError::Invalid);
        }
        Ok(updated)
    }
}

impl Store {
    pub async fn audit_sinks(&self) -> Result<Vec<AuditSink>> {
        let sql = "SELECT id, kind, target, enabled <> 0 AS enabled, secret, filter,
            created_at, last_ok_at, last_err_at, last_err_msg FROM audit_sinks ORDER BY id";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(sql).fetch_all(pool).await,
            Pool::Postgres(pool) => sqlx::query_as(sql).fetch_all(pool).await,
        }
        .context("list audit sinks")
    }

    pub async fn change_audit_sink(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
        change: AuditSinkChange,
        request: LoginContext<'_>,
    ) -> Result<i64, AuditSinkError> {
        let mut tx = self.begin_site_write_transaction().await?;
        let admin = lock_site_admin(&mut tx, actor_id, credential)
            .await?
            .ok_or(AuditSinkError::Forbidden)?;
        let timestamp = now();
        let (id, action, target) = match change {
            AuditSinkChange::Create(patch) => {
                let config = AuditSinkConfig::default().with_patch(patch)?;
                let id = storage_query!(&mut tx, sqlx::query_scalar(
                    "INSERT INTO audit_sinks (kind, target, enabled, secret, filter, created_at)
                     VALUES ($1, $2, $3, $4, $5, $6) RETURNING id"
                ).bind(&config.kind).bind(&config.target).bind(i64::from(config.enabled))
                    .bind(&config.secret).bind(&config.filter).bind(&timestamp), fetch_one)
                .context("create audit sink")?;
                (id, "audit_sink.create", config.kind)
            }
            AuditSinkChange::Update(id, patch) => {
                let config = load_config(&mut tx, id)
                    .await?
                    .ok_or(AuditSinkError::Missing)?
                    .with_patch(patch)?;
                storage_query!(&mut tx, sqlx::query(
                    "UPDATE audit_sinks SET kind = $1, target = $2, enabled = $3, secret = $4, filter = $5 WHERE id = $6"
                ).bind(&config.kind).bind(&config.target).bind(i64::from(config.enabled))
                    .bind(&config.secret).bind(&config.filter).bind(id), execute)
                    .context("update audit sink")?;
                (id, "audit_sink.update", config.kind)
            }
            AuditSinkChange::Delete(id) => {
                let removed = storage_query!(
                    &mut tx,
                    sqlx::query_scalar::<_, i64>(
                        "DELETE FROM audit_sinks WHERE id = $1 RETURNING id"
                    )
                    .bind(id),
                    fetch_optional
                )
                .context("delete audit sink")?;
                removed.ok_or(AuditSinkError::Missing)?;
                (id, "audit_sink.delete", String::new())
            }
        };
        storage_query!(&mut tx, sqlx::query(
            "INSERT INTO audit_events (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent)
             VALUES ($1, $2, $3, $4, 'audit_sink', $5, $6, $7, $8)"
        ).bind(timestamp).bind(actor_id).bind(admin).bind(action).bind(id).bind(target)
            .bind(request.ip).bind(request.user_agent), execute).context("record audit sink change")?;
        tx.commit().await.context("commit audit sink change")?;
        Ok(id)
    }
}

async fn load_config(tx: &mut UploadTransaction, id: i64) -> Result<Option<AuditSinkConfig>> {
    let sql = tx.locking_sql(
        "SELECT kind, target, enabled <> 0 AS enabled, secret, filter FROM audit_sinks WHERE id = $1",
        "SELECT kind, target, enabled <> 0 AS enabled, secret, filter FROM audit_sinks WHERE id = $1 FOR NO KEY UPDATE",
    );
    storage_query!(tx, sqlx::query_as(sql).bind(id), fetch_optional)
        .context("load audit sink configuration")
}
