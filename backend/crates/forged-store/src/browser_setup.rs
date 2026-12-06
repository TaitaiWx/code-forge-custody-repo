use std::future::Future;

use anyhow::Context;
use serde::Serialize;

use crate::{
    BrowserSession, Identity, LfsUploadError, LoginContext, Pool, Store,
    browser_sessions::issue_session,
    catalog::{INSERT_USER, SETUP_OCCUPIED, account_namespace_conflict, hash_password, now},
    lfs_write::{UploadTransaction, storage_query},
};

#[derive(Default, Serialize, sqlx::FromRow)]
pub struct PublicSiteSettings {
    pub site_name: String,
    pub allow_registration: bool,
}

pub struct BrowserPasswordHash(String);

impl BrowserPasswordHash {
    pub fn new(password: &str) -> anyhow::Result<Self> {
        Ok(Self(hash_password(password)?))
    }

    pub(crate) fn as_str(&self) -> &str {
        &self.0
    }
}

#[derive(Debug)]
pub enum BrowserSetupError {
    ReadOnly,
    SetupComplete,
    SetupRequired,
    RegistrationDisabled,
    TwoFactorRequired,
    Maintenance(String),
    AccountTaken,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for BrowserSetupError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

#[derive(Default, sqlx::FromRow)]
struct AccountCreationPolicy {
    allow_registration: bool,
    require_2fa: bool,
    maintenance: Option<String>,
}

impl Store {
    pub async fn public_site_settings(&self) -> anyhow::Result<PublicSiteSettings> {
        let sql = "SELECT site_name, allow_registration <> 0 AS allow_registration
            FROM site_settings WHERE id = 1";
        let settings: Option<PublicSiteSettings> = match &self.pool {
            Pool::Sqlite(pool) => sqlx::query_as(sql).fetch_optional(pool).await,
            Pool::Postgres(pool) => sqlx::query_as(sql).fetch_optional(pool).await,
        }
        .context("read public site settings")?;
        Ok(settings.unwrap_or_default())
    }

    pub async fn initialize_browser_admin(
        &self,
        username: &str,
        email: &str,
        password: BrowserPasswordHash,
        info: LoginContext<'_>,
        provision_key: impl Future<Output = anyhow::Result<()>> + Send,
    ) -> Result<BrowserSession, BrowserSetupError> {
        let (mut tx, identity) = self
            .prepare_initial_admin(username, email, password, info)
            .await?;
        let session = issue_session(&mut tx, identity, info, "setup", None).await?;
        complete_setup(tx, provision_key).await?;
        Ok(session)
    }

    pub async fn initialize_cli_admin(
        &self,
        username: &str,
        email: &str,
        password: BrowserPasswordHash,
        provision_key: impl Future<Output = anyhow::Result<()>> + Send,
    ) -> Result<i64, BrowserSetupError> {
        let info = LoginContext {
            ip: "",
            user_agent: "forged init",
        };
        let (tx, identity) = self
            .prepare_initial_admin(username, email, password, info)
            .await?;
        complete_setup(tx, provision_key).await?;
        Ok(identity.id)
    }

    async fn prepare_initial_admin(
        &self,
        username: &str,
        email: &str,
        password: BrowserPasswordHash,
        info: LoginContext<'_>,
    ) -> Result<(UploadTransaction, Identity), BrowserSetupError> {
        let (mut tx, _) = self.begin_account_creation().await?;
        if let UploadTransaction::Postgres(tx) = &mut tx {
            sqlx::query("LOCK TABLE users IN SHARE ROW EXCLUSIVE MODE")
                .execute(&mut **tx)
                .await
                .context("lock initial account creation")?;
        }
        if setup_occupied(&mut tx).await? {
            return Err(BrowserSetupError::SetupComplete);
        }
        // Migrations keep the legacy default for upgrades and Go installs.
        // The first Rust administrator selects the durable dispatcher unless
        // the instance already has audit sinks configured.
        storage_query!(
            &mut tx,
            sqlx::query(
                "UPDATE audit_delivery_control SET engine = 'rust'
                 WHERE id = 1 AND engine = 'go' AND NOT EXISTS (SELECT 1 FROM audit_sinks)"
            ),
            execute
        )
        .context("select initial audit delivery engine")?;
        let identity = insert_account(&mut tx, username, email, password, true).await?;
        let sql = "INSERT INTO audit_events (ts, action, target_type, target_id, target_name, ip, user_agent, detail)
            VALUES ($1, 'site.setup', 'user', $2, $3, $4, $5, '{\"admin\":true}')";
        storage_query!(
            &mut tx,
            sqlx::query(sql)
                .bind(now())
                .bind(identity.id)
                .bind(username)
                .bind(info.ip)
                .bind(info.user_agent),
            execute
        )
        .context("audit site setup")?;
        Ok((tx, identity))
    }

    pub async fn register_browser_user(
        &self,
        username: &str,
        email: &str,
        password: BrowserPasswordHash,
        info: LoginContext<'_>,
    ) -> Result<BrowserSession, BrowserSetupError> {
        let (mut tx, policy) = self.begin_account_creation().await?;
        if !policy.allow_registration {
            return Err(BrowserSetupError::RegistrationDisabled);
        }
        if policy.require_2fa {
            return Err(BrowserSetupError::TwoFactorRequired);
        }
        if !setup_occupied(&mut tx).await? {
            return Err(BrowserSetupError::SetupRequired);
        }
        let identity = insert_account(&mut tx, username, email, password, false).await?;
        let session = issue_session(&mut tx, identity, info, "register", None).await?;
        tx.commit().await.context("commit registered account")?;
        Ok(session)
    }

    async fn begin_account_creation(
        &self,
    ) -> Result<(UploadTransaction, AccountCreationPolicy), BrowserSetupError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .map_err(|error| match error {
                LfsUploadError::ReadOnly => BrowserSetupError::ReadOnly,
                _ => BrowserSetupError::Unavailable(error.into()),
            })?;
        let mut policy = creation_policy(&mut tx).await?;
        if let Some(message) = policy.maintenance.take() {
            return Err(BrowserSetupError::Maintenance(message));
        }
        Ok((tx, policy))
    }
}

async fn complete_setup(
    tx: UploadTransaction,
    provision_key: impl Future<Output = anyhow::Result<()>> + Send,
) -> anyhow::Result<()> {
    provision_key
        .await
        .context("provision Forge internal key")?;
    tx.commit().await.context("commit initial account")
}

async fn creation_policy(tx: &mut UploadTransaction) -> anyhow::Result<AccountCreationPolicy> {
    let sql = "SELECT allow_registration <> 0 AS allow_registration,
               require_2fa_global <> 0 AS require_2fa,
               CASE WHEN maintenance <> 0 THEN maintenance_msg END AS maintenance
        FROM site_settings WHERE id = 1";
    let policy: Option<AccountCreationPolicy> =
        storage_query!(tx, sqlx::query_as(sql), fetch_optional)
            .context("read account creation policy")?;
    Ok(policy.unwrap_or_default())
}

async fn setup_occupied(tx: &mut UploadTransaction) -> anyhow::Result<bool> {
    storage_query!(tx, sqlx::query_scalar(SETUP_OCCUPIED), fetch_one)
        .context("check initial account")
}

async fn insert_account(
    tx: &mut UploadTransaction,
    username: &str,
    email: &str,
    password: BrowserPasswordHash,
    is_admin: bool,
) -> Result<Identity, BrowserSetupError> {
    let id: i64 = storage_query!(
        tx,
        sqlx::query_scalar(INSERT_USER)
            .bind(username)
            .bind(email)
            .bind(&password.0)
            .bind(i64::from(is_admin))
            .bind(now()),
        fetch_one
    )
    .map_err(|error| match error {
        error if account_namespace_conflict(&error) => BrowserSetupError::AccountTaken,
        error => BrowserSetupError::Unavailable(anyhow::Error::new(error).context("insert user")),
    })?;
    Ok(Identity {
        id,
        username: username.to_owned(),
        email: email.to_owned(),
        is_admin,
        email_verified_at: None,
    })
}
