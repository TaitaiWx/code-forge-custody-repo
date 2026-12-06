use anyhow::{Context, Result, anyhow, ensure};
use chrono::{Duration, SecondsFormat, Utc};

use crate::{
    AccountCredential, AccountMutationRejected, Identity, Store,
    account_credentials::lock_account_credential,
    authentication::{ACTIVE_IDENTITY, ACTIVE_USER},
    browser_sessions::login_during_maintenance,
    lfs_write::{UploadTransaction, storage_query},
};

const PASSWORD_RESET_TTL: Duration = Duration::minutes(30);
const EMAIL_VERIFICATION_TTL: Duration = Duration::hours(24);
const RESET_COOLDOWN: Duration = Duration::seconds(30);

pub struct BrowserRecoveryMail {
    pub email: String,
    pub token: String,
}

impl Store {
    pub async fn issue_browser_password_reset(
        &self,
        username: &str,
        email: &str,
        maintenance_admin: Option<i64>,
    ) -> Result<Option<BrowserRecoveryMail>> {
        let mut tx = self.begin_storage_transaction().await?;
        if !login_during_maintenance(&mut tx, maintenance_admin).await? {
            return Ok(None);
        }
        let account = match lock_reset_account(&mut tx, "username", username).await? {
            Some(account) => Some(account),
            None => lock_reset_account(&mut tx, "email", email).await?,
        };
        let Some((id, email, true)) = account else {
            return Ok(None);
        };
        if email.is_empty() {
            return Ok(None);
        }

        let at = Utc::now();
        let cutoff = (at - RESET_COOLDOWN).to_rfc3339_opts(SecondsFormat::Nanos, true);
        let sent_recently: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM password_resets
                 WHERE user_id = $1 AND rtrim(created_at, 'Z') > $2)"
            )
            .bind(id)
            .bind(cutoff.trim_end_matches('Z')),
            fetch_one
        )
        .context("check recent password reset issuance")?;
        if sent_recently {
            return Ok(None);
        }

        let token = recovery_token()?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO password_resets (token, user_id, created_at, expires_at)
                 VALUES ($1, $2, $3, $4)"
            )
            .bind(&token)
            .bind(id)
            .bind(at.to_rfc3339_opts(SecondsFormat::Nanos, true))
            .bind((at + PASSWORD_RESET_TTL).to_rfc3339_opts(SecondsFormat::Nanos, true)),
            execute
        )
        // The database error can contain the token if an insert conflicts.
        .map_err(|_| anyhow!("insert account password reset"))?;
        tx.commit()
            .await
            .context("commit password reset issuance")?;
        Ok(Some(BrowserRecoveryMail { email, token }))
    }

    pub async fn issue_browser_email_verification(
        &self,
        id: i64,
        expected_email: &str,
        credential: AccountCredential<'_>,
    ) -> Result<BrowserRecoveryMail> {
        let mut tx = self.begin_storage_transaction().await?;
        let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
        let sql = format!("{ACTIVE_IDENTITY} WHERE u.id = $1 AND {ACTIVE_USER}{lock}");
        let account: Identity = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
            fetch_optional
        )
        .context("lock account for email verification")?
        .ok_or(AccountMutationRejected::Inactive)?;
        ensure!(
            !account.email.is_empty()
                && account.email == expected_email
                && lock_account_credential(&mut tx, id, credential).await?,
            AccountMutationRejected::Inactive
        );
        ensure!(
            login_during_maintenance(&mut tx, account.is_admin.then_some(id)).await?,
            AccountMutationRejected::Maintenance
        );

        let at = Utc::now();
        let token = recovery_token()?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO email_verifications (token, user_id, email, created_at, expires_at)
                 VALUES ($1, $2, $3, $4, $5)"
            )
            .bind(&token)
            .bind(id)
            .bind(&account.email)
            .bind(at.to_rfc3339_opts(SecondsFormat::Nanos, true))
            .bind((at + EMAIL_VERIFICATION_TTL).to_rfc3339_opts(SecondsFormat::Nanos, true)),
            execute
        )
        .map_err(|_| anyhow!("insert account email verification"))?;
        tx.commit()
            .await
            .context("commit email verification issuance")?;
        Ok(BrowserRecoveryMail {
            email: account.email,
            token,
        })
    }
}

async fn lock_reset_account(
    tx: &mut UploadTransaction,
    field: &'static str,
    value: &str,
) -> Result<Option<(i64, String, bool)>> {
    if value.is_empty() {
        return Ok(None);
    }
    let parameter = tx.locking_sql("$1", "CAST($1 AS citext)");
    let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
    let sql = format!(
        "SELECT u.id, CAST(u.email AS TEXT),
                ({ACTIVE_USER} AND u.auth_source <> 'ldap' AND u.auth_source NOT LIKE 'oidc:%') FROM users u
         WHERE u.{field} = {parameter}{lock}"
    );
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(value),
        fetch_optional
    )
    .context("look up account for password reset")
}

fn recovery_token() -> Result<String> {
    let mut bytes = [0; 24];
    getrandom::fill(&mut bytes).map_err(|_| anyhow!("generate account recovery token"))?;
    Ok(hex::encode(bytes))
}
