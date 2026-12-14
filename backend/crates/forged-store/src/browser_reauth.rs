use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::{
    Identity, Pool, Store, VerifiedPassword,
    authentication::ACTIVE_USER,
    browser_totp::{sha256_hex, verify_code},
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

const RECENT_LOGIN: SignedDuration = SignedDuration::from_mins(10);
const SELECT_BROWSER: &str = "SELECT u.id, CAST(u.username AS TEXT) AS username,
    CAST(u.email AS TEXT) AS email, u.email_verified_at, u.is_admin <> 0 AS is_admin,
    u.password_hash, u.totp_secret, u.totp_enabled <> 0 AS totp_enabled, s.created_at
    FROM users u JOIN sessions s ON s.user_id = u.id";

#[derive(sqlx::FromRow)]
pub struct CredentialBrowser {
    #[sqlx(flatten)]
    pub identity: Identity,
    pub totp_enabled: bool,
    password_hash: String,
    totp_secret: String,
    created_at: String,
}

#[derive(Clone, Serialize, Deserialize)]
pub struct BrowserCredentialProof {
    pub(crate) user_id: i64,
    verification: String,
    pub(crate) verified_password: bool,
}

pub enum BrowserCredentialError {
    PasswordRequired,
    PasswordChanged,
    InvalidTotp,
}

impl CredentialBrowser {
    pub fn recent(&self) -> bool {
        let now = Timestamp::now();
        self.created_at
            .parse::<Timestamp>()
            .is_ok_and(|created| created <= now && now.duration_since(created) <= RECENT_LOGIN)
    }

    pub fn credential_proof(
        &self,
        password: Option<VerifiedPassword>,
        code: &str,
    ) -> std::result::Result<BrowserCredentialProof, BrowserCredentialError> {
        let verified_password = password.is_some();
        match password {
            Some(VerifiedPassword(password)) => {
                if password.id != self.identity.id || password.password_hash != self.password_hash {
                    return Err(BrowserCredentialError::PasswordChanged);
                }
                if self.totp_enabled
                    && !verify_code(&self.totp_secret, code.trim(), Timestamp::now().as_second())
                {
                    return Err(BrowserCredentialError::InvalidTotp);
                }
            }
            None if !self.recent() => return Err(BrowserCredentialError::PasswordRequired),
            None => {}
        }
        Ok(BrowserCredentialProof {
            user_id: self.identity.id,
            verification: self.digest(),
            verified_password,
        })
    }

    fn digest(&self) -> String {
        if self.totp_enabled {
            sha256_hex(&format!(
                "totp\0{}\0{}",
                self.password_hash, self.totp_secret
            ))
        } else {
            sha256_hex(&format!("password\0{}", self.password_hash))
        }
    }
}

impl Store {
    pub async fn credential_browser(&self, token: &str) -> Result<Option<CredentialBrowser>> {
        let sql = format!(
            "{SELECT_BROWSER} WHERE s.token = $1 AND rtrim(s.expires_at, 'Z') > $2 AND {ACTIVE_USER}"
        );
        let cutoff = now();
        let cutoff = cutoff.trim_end_matches('Z');
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(token)
                    .bind(cutoff)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(token)
                    .bind(cutoff)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read browser credentials")
    }
}

pub(crate) async fn lock_credential_browser(
    tx: &mut UploadTransaction,
    token: &str,
    proof: &BrowserCredentialProof,
) -> Result<Option<CredentialBrowser>> {
    // User mutations lock the user before touching sessions or factors.
    let user_lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
    let lock_user =
        format!("SELECT u.id FROM users u WHERE u.id = $1 AND {ACTIVE_USER}{user_lock}");
    let user: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(lock_user)).bind(proof.user_id),
        fetch_optional
    )
    .context("lock credential owner")?;
    if user.is_none() {
        return Ok(None);
    }

    let session_lock = tx.locking_sql("", " FOR SHARE OF s");
    let sql = format!(
        "{SELECT_BROWSER} WHERE s.token = $1 AND u.id = $2 AND rtrim(s.expires_at, 'Z') > $3 AND {ACTIVE_USER}{session_lock}"
    );
    let cutoff = now();
    let current: Option<CredentialBrowser> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(token)
            .bind(proof.user_id)
            .bind(cutoff.trim_end_matches('Z')),
        fetch_optional
    )
    .context("lock browser session")?;
    Ok(current.filter(|current| current.digest() == proof.verification))
}
