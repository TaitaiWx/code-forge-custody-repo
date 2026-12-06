use anyhow::{Context, Result, anyhow};
use serde::Serialize;
use serde_json::json;

use crate::{
    AccountCredential, LoginContext, Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    site_settings::lock_site_admin,
};

#[derive(Clone, PartialEq, Eq, sqlx::FromRow)]
pub struct SsoProviderVersion {
    pub id: i64,
    pub revision: String,
    pub updated_at: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct SsoProviderDisplay {
    pub name: String,
    pub display_name: String,
}

#[derive(sqlx::FromRow)]
pub struct SsoProviderConfigRow {
    #[sqlx(flatten)]
    pub version: SsoProviderVersion,
    pub config_blob: Vec<u8>,
    pub encrypted: bool,
    pub display_name: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct SsoProviderSummary {
    pub kind: String,
    #[serde(flatten)]
    #[sqlx(flatten)]
    pub labels: SsoProviderDisplay,
}

pub struct SsoProviderDefinition<'a> {
    pub display_name: &'a str,
    pub encrypted_config: &'a [u8],
    pub expected: Option<&'a SsoProviderVersion>,
}

pub enum SsoProviderMutation<'a> {
    Save(SsoProviderDefinition<'a>),
    Delete(&'a SsoProviderVersion),
}

pub enum SsoProviderWriteError {
    AdminRequired,
    Changed,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for SsoProviderWriteError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl Store {
    pub async fn sso_provider_displays(&self, kind: &str) -> Result<Vec<SsoProviderDisplay>> {
        let sql = "SELECT name, COALESCE(NULLIF(display_name, ''), name) AS display_name
            FROM sso_providers WHERE kind = $1 ORDER BY name";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(sql).bind(kind).fetch_all(pool).await,
            Pool::Postgres(pool) => sqlx::query_as(sql).bind(kind).fetch_all(pool).await,
        }
        .context("list configured SSO providers")
    }

    pub async fn sso_provider_config(
        &self,
        kind: &str,
        name: &str,
    ) -> Result<Option<SsoProviderConfigRow>> {
        let sql = "SELECT id, revision, updated_at, display_name, config_blob, is_encrypted <> 0 AS encrypted
            FROM sso_providers WHERE kind = $1 AND name = $2";
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sql)
                    .bind(kind)
                    .bind(name)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sql)
                    .bind(kind)
                    .bind(name)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read current SSO configuration")
    }

    pub async fn sso_provider_summaries(&self) -> Result<Vec<SsoProviderSummary>> {
        let sql = "SELECT kind, name, COALESCE(NULLIF(display_name, ''), name) AS display_name
            FROM sso_providers WHERE kind IN ('oidc', 'saml') ORDER BY kind, name";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(sql).fetch_all(pool).await,
            Pool::Postgres(pool) => sqlx::query_as(sql).fetch_all(pool).await,
        }
        .context("read SSO provider summaries")
    }

    pub async fn sso_provider_version(
        &self,
        kind: &str,
        name: &str,
    ) -> Result<Option<SsoProviderVersion>> {
        let sql =
            "SELECT id, revision, updated_at FROM sso_providers WHERE kind = $1 AND name = $2";
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sql)
                    .bind(kind)
                    .bind(name)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sql)
                    .bind(kind)
                    .bind(name)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read SSO provider revision")
    }

    pub async fn mutate_sso_provider(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
        kind: &str,
        name: &str,
        mutation: SsoProviderMutation<'_>,
        request: LoginContext<'_>,
    ) -> Result<i64, SsoProviderWriteError> {
        let mut tx = self.begin_site_write_transaction().await?;
        let admin = lock_site_admin(&mut tx, actor_id, credential)
            .await?
            .ok_or(SsoProviderWriteError::AdminRequired)?;
        let timestamp = now();
        let (id, action) = match mutation {
            SsoProviderMutation::Save(definition) => (
                save_provider(&mut tx, kind, name, definition, &timestamp).await?,
                "sso.provider.upsert",
            ),
            SsoProviderMutation::Delete(expected) => (
                delete_provider(&mut tx, kind, name, expected).await?,
                "sso.provider.delete",
            ),
        };
        let id = id.ok_or(SsoProviderWriteError::Changed)?;
        let target = format!("{kind}:{name}");
        let detail = json!({ "id": id }).to_string();
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO audit_events
            (ts, actor_id, actor_name, action, target_type, target_name, ip, user_agent, detail)
            VALUES ($1, $2, $3, $4, 'system', $5, $6, $7, $8)"
            )
            .bind(&timestamp)
            .bind(actor_id)
            .bind(&admin)
            .bind(action)
            .bind(&target)
            .bind(request.ip)
            .bind(request.user_agent)
            .bind(detail),
            execute
        )
        .context("audit SSO provider change")?;
        tx.commit().await.context("commit SSO provider change")?;
        Ok(id)
    }
}

async fn save_provider(
    tx: &mut UploadTransaction,
    kind: &str,
    name: &str,
    definition: SsoProviderDefinition<'_>,
    timestamp: &str,
) -> Result<Option<i64>> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|error| anyhow!("generate SSO provider revision: {error}"))?;
    let revision = hex::encode(bytes);
    // Apply only to the provider revision from before discovery. This also
    // keeps a concurrent delete from being undone by an in-flight edit.
    match definition.expected {
        Some(expected) => storage_query!(tx, sqlx::query_scalar("UPDATE sso_providers
            SET display_name = $3, config_blob = $4, is_encrypted = 1, updated_at = $5, revision = $6
            WHERE kind = $1 AND name = $2 AND id = $7 AND revision = $8 AND updated_at = $9 RETURNING id")
            .bind(kind).bind(name).bind(definition.display_name).bind(definition.encrypted_config)
            .bind(timestamp).bind(&revision).bind(expected.id).bind(&expected.revision).bind(&expected.updated_at), fetch_optional),
        None => storage_query!(tx, sqlx::query_scalar("INSERT INTO sso_providers
            (kind, name, display_name, config_blob, is_encrypted, created_at, updated_at, revision)
            VALUES ($1, $2, $3, $4, 1, $5, $5, $6) ON CONFLICT(kind, name) DO NOTHING RETURNING id")
            .bind(kind).bind(name).bind(definition.display_name).bind(definition.encrypted_config)
            .bind(timestamp).bind(&revision), fetch_optional),
    }.context("write SSO provider configuration")
}

async fn delete_provider(
    tx: &mut UploadTransaction,
    kind: &str,
    name: &str,
    expected: &SsoProviderVersion,
) -> Result<Option<i64>> {
    storage_query!(tx, sqlx::query_scalar("DELETE FROM sso_providers
        WHERE kind = $1 AND name = $2 AND id = $3 AND revision = $4 AND updated_at = $5 RETURNING id")
        .bind(kind).bind(name).bind(expected.id).bind(&expected.revision).bind(&expected.updated_at), fetch_optional)
        .context("delete current SSO provider configuration")
}

pub(crate) async fn lock_sso_provider_version(
    tx: &mut UploadTransaction,
    version: &SsoProviderVersion,
) -> Result<bool> {
    let lock = tx.locking_sql("", " FOR SHARE");
    let sql = format!(
        "SELECT id FROM sso_providers WHERE id = $1 AND revision = $2 AND updated_at = $3{lock}"
    );
    let id: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(version.id)
            .bind(&version.revision)
            .bind(&version.updated_at),
        fetch_optional
    )
    .context("lock SSO provider configuration")?;
    Ok(id.is_some())
}
