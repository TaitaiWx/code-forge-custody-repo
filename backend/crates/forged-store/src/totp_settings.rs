use anyhow::{Context, anyhow};
use data_encoding::BASE32_NOPAD;
use jiff::Timestamp;

use crate::{
    LoginContext, Pool, Store,
    authentication::ACTIVE_USER,
    browser_totp::{sha256_hex, verify_code},
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

pub struct TotpEnrollment {
    pub username: String,
    pub secret: String,
}

pub enum TotpSettingsError {
    InactiveAccount,
    Maintenance,
    AlreadyEnabled,
    NotEnrolled,
    Disabled,
    InvalidCode,
    Changed,
    Storage(anyhow::Error),
}

impl From<anyhow::Error> for TotpSettingsError {
    fn from(error: anyhow::Error) -> Self {
        Self::Storage(error)
    }
}

type Result<T> = std::result::Result<T, TotpSettingsError>;

#[derive(sqlx::FromRow)]
struct AccountFactor {
    id: i64,
    username: String,
    secret: String,
    enabled: bool,
    writable: bool,
}

impl Store {
    pub async fn account_totp_status(&self, user_id: i64) -> Result<bool> {
        let sql =
            format!("SELECT u.totp_enabled <> 0 FROM users u WHERE u.id = $1 AND {ACTIVE_USER}");
        let enabled = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(user_id)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(user_id)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read account TOTP status")?;
        enabled.ok_or(TotpSettingsError::InactiveAccount)
    }

    pub async fn enroll_account_totp(&self, user_id: i64) -> Result<TotpEnrollment> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin TOTP enrollment")?;
        let factor = lock_factor(&mut tx, user_id).await?;
        if factor.enabled {
            return Err(TotpSettingsError::AlreadyEnabled);
        }
        let mut random = [0; 20];
        getrandom::fill(&mut random).map_err(|error| anyhow!("generate TOTP secret: {error}"))?;
        let secret = BASE32_NOPAD.encode(&random);
        set_factor(&mut tx, &factor, &secret, false).await?;
        tx.commit().await.context("commit TOTP enrollment")?;
        Ok(TotpEnrollment {
            username: factor.username,
            secret,
        })
    }

    pub async fn verify_account_totp(
        &self,
        user_id: i64,
        code: &str,
        context: LoginContext<'_>,
    ) -> Result<Vec<String>> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin TOTP verification")?;
        let factor = lock_factor(&mut tx, user_id).await?;
        if factor.secret.is_empty() {
            return Err(TotpSettingsError::NotEnrolled);
        }
        if !verify_code(&factor.secret, code, Timestamp::now().as_second()) {
            return Err(TotpSettingsError::InvalidCode);
        }
        set_factor(&mut tx, &factor, &factor.secret, true).await?;
        if !factor.enabled {
            delete_totp_login_challenges(&mut tx, user_id).await?;
        }
        let codes = replace_recovery_codes(&mut tx, user_id).await?;
        audit_factor_change(&mut tx, &factor, "auth.2fa_enable", context).await?;
        tx.commit().await.context("commit TOTP verification")?;
        Ok(codes)
    }

    pub async fn disable_account_totp(
        &self,
        user_id: i64,
        code: &str,
        context: LoginContext<'_>,
    ) -> Result<()> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin disabling TOTP")?;
        let factor = lock_factor(&mut tx, user_id).await?;
        if !factor.enabled {
            return Err(TotpSettingsError::Disabled);
        }
        if !verify_code(&factor.secret, code, Timestamp::now().as_second()) {
            return Err(TotpSettingsError::InvalidCode);
        }
        set_factor(&mut tx, &factor, "", false).await?;
        delete_totp_login_challenges(&mut tx, user_id).await?;
        delete_recovery_codes(&mut tx, user_id).await?;
        audit_factor_change(&mut tx, &factor, "auth.2fa_disable", context).await?;
        tx.commit().await.context("commit disabling TOTP")?;
        Ok(())
    }

    pub async fn account_totp_recovery_status(&self, user_id: i64) -> Result<(i64, i64)> {
        let sql = format!(
            "SELECT COUNT(CASE WHEN r.used_at IS NULL THEN r.id END), COUNT(r.id)
             FROM users u LEFT JOIN totp_recovery_codes r ON r.user_id = u.id
             WHERE u.id = $1 AND {ACTIVE_USER} GROUP BY u.id"
        );
        let counts = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(user_id)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(user_id)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("read TOTP recovery codes status")?;
        counts.ok_or(TotpSettingsError::InactiveAccount)
    }

    pub async fn replace_account_totp_recovery_codes(&self, user_id: i64) -> Result<Vec<String>> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin replacing TOTP recovery codes")?;
        let factor = lock_factor(&mut tx, user_id).await?;
        if !factor.enabled {
            return Err(TotpSettingsError::Disabled);
        }
        let codes = replace_recovery_codes(&mut tx, user_id).await?;
        tx.commit().await.context("commit TOTP recovery codes")?;
        Ok(codes)
    }
}

async fn lock_factor(tx: &mut UploadTransaction, user_id: i64) -> Result<AccountFactor> {
    let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
    let sql = format!(
        "SELECT u.id, CAST(u.username AS TEXT) AS username,
                u.totp_secret AS secret, u.totp_enabled <> 0 AS enabled,
                u.is_admin <> 0 OR NOT EXISTS (
                    SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0
                ) AS writable
         FROM users u WHERE u.id = $1 AND {ACTIVE_USER}{lock}"
    );
    let factor: Option<AccountFactor> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(user_id),
        fetch_optional
    )
    .context("lock account TOTP factor")?;
    let factor = factor.ok_or(TotpSettingsError::InactiveAccount)?;
    if !factor.writable {
        return Err(TotpSettingsError::Maintenance);
    }
    Ok(factor)
}

async fn set_factor(
    tx: &mut UploadTransaction,
    factor: &AccountFactor,
    secret: &str,
    enabled: bool,
) -> Result<()> {
    let changed: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(
            "UPDATE users SET totp_secret = $2, totp_enabled = $3, updated_at = $4
             WHERE id = $1 AND totp_secret = $5 AND (totp_enabled <> 0) = $6
             RETURNING id"
        )
        .bind(factor.id)
        .bind(secret)
        .bind(i64::from(enabled))
        .bind(now())
        .bind(&factor.secret)
        .bind(factor.enabled),
        fetch_optional
    )
    .context("save account TOTP factor")?;
    changed.map(|_| ()).ok_or(TotpSettingsError::Changed)
}

pub(crate) async fn delete_totp_login_challenges(
    tx: &mut UploadTransaction,
    user_id: i64,
) -> anyhow::Result<()> {
    storage_query!(
        tx,
        sqlx::query(
            "DELETE FROM auth_challenges WHERE user_id = $1 AND kind IN ('totp-login', 'ldap-totp-login')"
        )
        .bind(user_id),
        execute
    )
    .context("invalidate pending TOTP login challenges")
}

pub(crate) async fn delete_recovery_codes(
    tx: &mut UploadTransaction,
    user_id: i64,
) -> anyhow::Result<()> {
    storage_query!(
        tx,
        sqlx::query("DELETE FROM totp_recovery_codes WHERE user_id = $1").bind(user_id),
        execute
    )
    .context("delete TOTP recovery codes")
}

async fn replace_recovery_codes(
    tx: &mut UploadTransaction,
    user_id: i64,
) -> anyhow::Result<Vec<String>> {
    delete_recovery_codes(tx, user_id).await?;
    let mut codes = Vec::with_capacity(10);
    let created_at = now();
    for _ in 0..10 {
        let code = generate_recovery_code()?;
        storage_query!(
            &mut *tx,
            sqlx::query(
                "INSERT INTO totp_recovery_codes (user_id, code_hash, created_at) VALUES ($1, $2, $3)"
            )
            .bind(user_id)
            .bind(sha256_hex(&code))
            .bind(&created_at),
            execute
        )
        .context("save TOTP recovery code")?;
        codes.push(code);
    }
    Ok(codes)
}

fn generate_recovery_code() -> anyhow::Result<String> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    let mut randomness = [0; 12];
    getrandom::fill(&mut randomness)
        .map_err(|error| anyhow!("generate TOTP recovery code: {error}"))?;
    let mut code = String::with_capacity(14);
    for (position, byte) in randomness.into_iter().enumerate() {
        if position == 4 || position == 8 {
            code.push('-');
        }
        code.push(char::from(ALPHABET[usize::from(byte) % ALPHABET.len()]));
    }
    Ok(code)
}

async fn audit_factor_change(
    tx: &mut UploadTransaction,
    factor: &AccountFactor,
    action: &str,
    context: LoginContext<'_>,
) -> anyhow::Result<()> {
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO audit_events
             (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent)
             VALUES ($1, $2, $3, $4, 'user', $2, $3, $5, $6)"
        )
        .bind(now())
        .bind(factor.id)
        .bind(&factor.username)
        .bind(action)
        .bind(context.ip)
        .bind(context.user_agent),
        execute
    )
    .context("record TOTP audit event")
}
