use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::json;

use crate::{
    AccountCredential, LoginContext, Pool, Store,
    account_credentials::lock_account_credential,
    authentication::ACTIVE_USER,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

const SITE_FIELDS: &str = "maintenance <> 0 AS maintenance, maintenance_msg,
    allow_registration <> 0 AS allow_registration,
    default_repo_private <> 0 AS default_repo_private, site_name,
    COALESCE(NULLIF(updated_at, ''), '0001-01-01T00:00:00Z') AS updated_at";

#[derive(Serialize, sqlx::FromRow)]
pub struct AdminSiteSettings {
    pub maintenance: bool,
    pub maintenance_msg: String,
    allow_registration: bool,
    default_repo_private: bool,
    site_name: String,
    updated_at: String,
}

#[derive(serde::Deserialize, Serialize)]
pub struct SiteSettingsPatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub site_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_registration: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_repo_private: Option<bool>,
}

pub enum SiteSettingsChange {
    Patch(SiteSettingsPatch),
    Maintenance {
        enabled: bool,
        message: String,
    },
    RequireTwoFactor(bool),
    Smtp {
        encrypted: String,
        revision: i64,
        enabled: bool,
    },
}

impl Store {
    pub async fn smtp_settings(&self) -> Result<(i64, String)> {
        const QUERY: &str = "SELECT smtp_revision, smtp_config FROM site_settings WHERE id=1";
        Ok(match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(QUERY).fetch_one(pool).await?,
            Pool::Postgres(pool) => sqlx::query_as(QUERY).fetch_one(pool).await?,
        })
    }

    pub async fn admin_site_settings(&self) -> Result<AdminSiteSettings> {
        let sql = format!("SELECT {SITE_FIELDS} FROM site_settings WHERE id = 1");
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .fetch_one(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .fetch_one(pool)
                    .await
            }
        }
        .context("read site settings")
    }

    pub async fn change_site_settings(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
        change: SiteSettingsChange,
        request: LoginContext<'_>,
    ) -> Result<Option<AdminSiteSettings>> {
        let mut tx = self.begin_site_write_transaction().await?;
        let Some(admin) = lock_site_admin(&mut tx, actor_id, credential).await? else {
            return Ok(None);
        };

        if let SiteSettingsChange::Smtp { revision, .. } = &change {
            let current: i64 = storage_query!(
                &mut tx,
                sqlx::query_scalar("SELECT smtp_revision FROM site_settings WHERE id=1"),
                fetch_one
            )?;
            if current != *revision {
                return Ok(None);
            }
        }
        let settings = apply_site_change(&mut tx, change, actor_id, &admin, request).await?;
        tx.commit().await.context("commit site settings")?;
        Ok(Some(settings))
    }

    pub(crate) async fn begin_site_write_transaction(&self) -> Result<UploadTransaction> {
        self.require_write_access()?;
        Ok(match &self.pool {
            Pool::Sqlite(pool) => {
                UploadTransaction::Sqlite(pool.begin_with("BEGIN IMMEDIATE").await?)
            }
            Pool::Postgres(pool) => {
                // Take the site lock exclusively before any account lock.
                // Ordinary writes take a shared site lock before checking policy.
                let mut tx = pool.begin().await?;
                sqlx::query_scalar::<_, i64>(
                    "SELECT id FROM site_settings WHERE id = 1 FOR NO KEY UPDATE",
                )
                .fetch_one(&mut *tx)
                .await
                .context("lock site settings")?;
                UploadTransaction::Postgres(tx)
            }
        })
    }
}

pub(crate) async fn lock_site_admin(
    tx: &mut UploadTransaction,
    actor_id: i64,
    credential: AccountCredential<'_>,
) -> Result<Option<String>> {
    let lock = tx.locking_sql("", " FOR SHARE OF u");
    let sql = format!(
        "SELECT CAST(u.username AS TEXT) FROM users u
        WHERE u.id = $1 AND u.is_admin <> 0 AND {ACTIVE_USER}{lock}"
    );
    let admin: Option<String> = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(actor_id),
        fetch_optional
    )
    .context("recheck site administrator")?;
    if admin.is_none() || !lock_account_credential(tx, actor_id, credential).await? {
        return Ok(None);
    }
    Ok(admin)
}

async fn apply_site_change(
    tx: &mut UploadTransaction,
    change: SiteSettingsChange,
    actor_id: i64,
    admin: &str,
    request: LoginContext<'_>,
) -> Result<AdminSiteSettings> {
    let read_sql = format!("SELECT {SITE_FIELDS} FROM site_settings WHERE id = 1");
    let timestamp = now();
    let (action, detail) = match change {
        SiteSettingsChange::Patch(patch) => {
            if patch.site_name.is_none()
                && patch.allow_registration.is_none()
                && patch.default_repo_private.is_none()
            {
                return storage_query!(
                    tx,
                    sqlx::query_as(sqlx::AssertSqlSafe(read_sql)),
                    fetch_one
                )
                .context("read site settings");
            }
            let detail = serde_json::to_value(&patch)?;
            let sql = "UPDATE site_settings SET site_name = COALESCE($1, site_name),
                allow_registration = COALESCE($2, allow_registration),
                default_repo_private = COALESCE($3, default_repo_private), updated_at = $4
                WHERE id = 1";
            storage_query!(
                tx,
                sqlx::query(sql)
                    .bind(&patch.site_name)
                    .bind(patch.allow_registration.map(i64::from))
                    .bind(patch.default_repo_private.map(i64::from))
                    .bind(&timestamp),
                execute
            )
            .context("patch site settings")?;
            ("site.settings.update", detail)
        }
        SiteSettingsChange::Maintenance { enabled, message } => {
            let message = if message.is_empty() {
                "The site is undergoing maintenance."
            } else {
                &message
            };
            storage_query!(
                tx,
                sqlx::query(
                    "UPDATE site_settings
                SET maintenance = $1, maintenance_msg = $2, updated_at = $3 WHERE id = 1"
                )
                .bind(i64::from(enabled))
                .bind(message)
                .bind(&timestamp),
                execute
            )
            .context("update site maintenance")?;
            ("site.maintenance.set", json!({ "enabled": enabled }))
        }
        SiteSettingsChange::Smtp {
            encrypted, enabled, ..
        } => {
            storage_query!(
                tx,
                sqlx::query("UPDATE site_settings SET smtp_config=$1, smtp_revision=smtp_revision+1, updated_at=$2 WHERE id=1")
                    .bind(encrypted).bind(&timestamp),
                execute
            )?;
            ("site.smtp.set", json!({"enabled":enabled}))
        }
        SiteSettingsChange::RequireTwoFactor(required) => {
            storage_query!(
                tx,
                sqlx::query(
                    "UPDATE site_settings SET require_2fa_global = $1, updated_at = $2 WHERE id = 1"
                )
                .bind(i64::from(required))
                .bind(&timestamp),
                execute
            )
            .context("update site two-factor policy")?;
            ("site.require_2fa.set", json!({ "value": required }))
        }
    };
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO audit_events
            (ts, actor_id, actor_name, action, target_type, ip, user_agent, detail)
            VALUES ($1, $2, $3, $4, 'site', $5, $6, $7)"
        )
        .bind(&timestamp)
        .bind(actor_id)
        .bind(admin)
        .bind(action)
        .bind(request.ip)
        .bind(request.user_agent)
        .bind(detail.to_string()),
        execute
    )
    .context("audit site settings change")?;
    storage_query!(tx, sqlx::query_as(sqlx::AssertSqlSafe(read_sql)), fetch_one)
        .context("read updated site settings")
}
