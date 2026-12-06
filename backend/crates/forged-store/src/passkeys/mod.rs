mod challenges;
mod login;
mod management;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::{
    BrowserCredentialProof, CredentialBrowser, Pool, Store,
    browser_reauth::lock_credential_browser, browser_sessions::login_during_maintenance,
    lfs_write::UploadTransaction,
};

pub(crate) use login::passkey_can_finish_totp;
pub use login::{PasskeyLogin, VerifiedPasskeyUse};
pub use management::PasskeyRegistration;

const KEY_COLUMNS: &str =
    "id, user_id, rp_id, credential_id, name, credential, revision, created_at, last_used_at";

#[derive(Serialize, sqlx::FromRow)]
pub struct StoredPasskey {
    pub id: i64,
    pub rp_id: String,
    pub name: String,
    pub created_at: String,
    #[serde(skip_serializing_if = "String::is_empty")]
    pub last_used_at: String,
    #[serde(skip)]
    pub user_id: i64,
    #[serde(skip)]
    pub credential_id: String,
    #[serde(skip)]
    pub credential: String,
    #[serde(skip)]
    pub revision: i64,
}

pub enum PasskeyError {
    NotFound,
    InvalidProof,
    CredentialsChanged,
    AdminRequired,
    Maintenance,
    Limit,
    AlreadyRegistered,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for PasskeyError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl Store {
    pub async fn list_passkeys(&self, user_id: i64) -> Result<Vec<StoredPasskey>> {
        let sql = format!("SELECT {KEY_COLUMNS} FROM user_passkeys WHERE user_id = $1 ORDER BY id");
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(user_id)
                    .fetch_all(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(user_id)
                    .fetch_all(pool)
                    .await
            }
        }
        .context("list user passkeys")
    }

    pub async fn passkey_for_assertion(
        &self,
        rp_id: &str,
        credential_id: &str,
        handle: &str,
    ) -> Result<Option<StoredPasskey>> {
        let sql = format!("SELECT {KEY_COLUMNS} FROM user_passkeys WHERE rp_id = $1 AND credential_id = $2
            AND user_id IN (SELECT h.user_id FROM passkey_user_handles h JOIN users u ON u.id = h.user_id
            WHERE h.handle = $3 AND u.deleted_at = '' AND u.retired_at = '')");
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(rp_id)
                    .bind(credential_id)
                    .bind(handle)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(rp_id)
                    .bind(credential_id)
                    .bind(handle)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("resolve passkey account and handle")
    }
}

async fn verified_browser(
    tx: &mut UploadTransaction,
    session: &str,
    proof: &BrowserCredentialProof,
) -> Result<CredentialBrowser, PasskeyError> {
    if !proof.verified_password {
        return Err(PasskeyError::InvalidProof);
    }
    let browser = lock_credential_browser(tx, session, proof)
        .await?
        .ok_or(PasskeyError::CredentialsChanged)?;
    if !browser.identity.is_admin && !login_during_maintenance(tx, None).await? {
        return Err(PasskeyError::Maintenance);
    }
    Ok(browser)
}
