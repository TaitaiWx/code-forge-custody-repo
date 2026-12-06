mod issuance;

use anyhow::{Context, Result};

use crate::{
    BrowserPasswordHash, Pool, Store,
    browser_sessions::login_during_maintenance,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

pub use issuance::BrowserRecoveryMail;

pub enum BrowserRecovery {
    Completed,
    Invalid,
    Maintenance,
}

impl Store {
    pub async fn password_reset_pending(&self, token: &str) -> Result<bool> {
        let sql = "SELECT EXISTS (SELECT 1 FROM password_resets r JOIN users u ON u.id = r.user_id
            WHERE r.token = $1 AND r.used_at IS NULL AND rtrim(r.expires_at, 'Z') > $2
              AND u.deleted_at = '' AND u.retired_at = ''
              AND u.auth_source <> 'ldap' AND u.auth_source NOT LIKE 'oidc:%')";
        let at = now();
        let cutoff = at.trim_end_matches('Z');
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_scalar(sql)
                    .bind(token)
                    .bind(cutoff)
                    .fetch_one(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_scalar(sql)
                    .bind(token)
                    .bind(cutoff)
                    .fetch_one(pool)
                    .await
            }
        }
        .context("check pending password reset")
    }

    pub async fn redeem_browser_password_reset(
        &self,
        token: &str,
        password: BrowserPasswordHash,
        maintenance_admin: Option<i64>,
    ) -> Result<BrowserRecovery> {
        let mut tx = self.begin_storage_transaction().await?;
        if !login_during_maintenance(&mut tx, maintenance_admin).await? {
            return Ok(BrowserRecovery::Maintenance);
        }
        let Some(owner) = recovery_owner(&mut tx, "password_resets", token).await? else {
            return Ok(BrowserRecovery::Invalid);
        };
        if lock_account(&mut tx, owner, true).await?.is_none() {
            return Ok(BrowserRecovery::Invalid);
        }
        if !claim_token(&mut tx, "password_resets", token, owner).await? {
            return Ok(BrowserRecovery::Invalid);
        }
        storage_query!(
            &mut tx,
            sqlx::query("UPDATE users SET password_hash = $2, updated_at = $3 WHERE id = $1")
                .bind(owner)
                .bind(password.as_str())
                .bind(now()),
            execute
        )
        .context("reset account password")?;
        for sql in [
            "DELETE FROM sessions WHERE user_id = $1",
            "DELETE FROM auth_challenges WHERE user_id = $1 AND kind IN ('totp-login', 'ldap-totp-login')",
            "DELETE FROM password_resets WHERE user_id = $1 AND used_at IS NULL",
        ] {
            storage_query!(&mut tx, sqlx::query(sql).bind(owner), execute)
                .context("revoke credentials after password reset")?;
        }
        tx.commit().await.context("commit account password reset")?;
        Ok(BrowserRecovery::Completed)
    }

    pub async fn redeem_email_verification(
        &self,
        token: &str,
        maintenance_admin: Option<i64>,
    ) -> Result<BrowserRecovery> {
        let mut tx = self.begin_storage_transaction().await?;
        if !login_during_maintenance(&mut tx, maintenance_admin).await? {
            return Ok(BrowserRecovery::Maintenance);
        }
        let Some(owner) = recovery_owner(&mut tx, "email_verifications", token).await? else {
            return Ok(BrowserRecovery::Invalid);
        };
        let Some(current_email) = lock_account(&mut tx, owner, false).await? else {
            return Ok(BrowserRecovery::Invalid);
        };
        let expected: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT email FROM email_verifications WHERE token = $1 AND user_id = $2 AND used_at IS NULL"
            ).bind(token).bind(owner),
            fetch_optional
        ).context("read verification address")?;
        if expected.as_deref() != Some(current_email.as_str())
            || !claim_token(&mut tx, "email_verifications", token, owner).await?
        {
            return Ok(BrowserRecovery::Invalid);
        }
        storage_query!(
            &mut tx,
            sqlx::query("UPDATE users SET email_verified_at = $2 WHERE id = $1")
                .bind(owner)
                .bind(now()),
            execute
        )
        .context("verify account email")?;
        tx.commit().await.context("commit email verification")?;
        Ok(BrowserRecovery::Completed)
    }
}

async fn recovery_owner(
    tx: &mut UploadTransaction,
    table: &'static str,
    token: &str,
) -> Result<Option<i64>> {
    let at = now();
    let sql = format!(
        "SELECT user_id FROM {table} WHERE token = $1 AND used_at IS NULL
        AND rtrim(expires_at, 'Z') > $2"
    );
    storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(token)
            .bind(at.trim_end_matches('Z')),
        fetch_optional
    )
    .context("read account recovery token")
}

async fn lock_account(
    tx: &mut UploadTransaction,
    id: i64,
    for_password_reset: bool,
) -> Result<Option<String>> {
    let lock = tx.locking_sql("", " FOR NO KEY UPDATE");
    let sql = format!(
        "SELECT CAST(email AS TEXT) FROM users WHERE id = $1 AND deleted_at = '' AND retired_at = ''
         AND (NOT $2 OR (auth_source <> 'ldap' AND auth_source NOT LIKE 'oidc:%')){lock}"
    );
    storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(for_password_reset),
        fetch_optional
    )
    .context("lock account for recovery")
}

async fn claim_token(
    tx: &mut UploadTransaction,
    table: &'static str,
    token: &str,
    owner: i64,
) -> Result<bool> {
    let at = now();
    let sql = format!(
        "UPDATE {table} SET used_at = $3 WHERE token = $1 AND user_id = $2 AND used_at IS NULL
         AND rtrim(expires_at, 'Z') > $4 RETURNING user_id"
    );
    let claimed: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(token)
            .bind(owner)
            .bind(&at)
            .bind(at.trim_end_matches('Z')),
        fetch_optional
    )
    .context("claim account recovery token")?;
    Ok(claimed.is_some())
}
