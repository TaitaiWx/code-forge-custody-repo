use anyhow::{Context, Result, ensure};

use crate::{
    AccountCredential, BrowserPasswordHash, Identity, Store, VerifiedPassword,
    account_credentials::lock_account_credential,
    accounts::{AccountMutationRejected, MAINTENANCE},
    authentication::{ACTIVE_IDENTITY, ACTIVE_USER},
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

impl Store {
    pub async fn update_account_email(
        &self,
        id: i64,
        email: &str,
        credential: AccountCredential<'_>,
    ) -> Result<Identity> {
        let mut tx = self.begin_storage_transaction().await?;
        let lock = tx.locking_sql("", " FOR UPDATE OF u");
        let query = format!("{ACTIVE_IDENTITY} WHERE u.id = $1 AND {ACTIVE_USER}{lock}");
        let current: Identity = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(query)).bind(id),
            fetch_optional
        )
        .context("lock account for email change")?
        .ok_or(AccountMutationRejected::Inactive)?;
        ensure!(
            lock_account_credential(&mut tx, id, credential).await?,
            AccountMutationRejected::Inactive
        );
        require_account_writes(&mut tx, current.is_admin).await?;
        let changed = current.email != email;
        let updated: Identity = storage_query!(
            &mut tx,
            sqlx::query_as(
                "UPDATE users
                 SET email = $2, updated_at = $3,
                     email_verified_at = CASE WHEN $4 THEN NULL ELSE email_verified_at END
                 WHERE id = $1 AND deleted_at = '' AND retired_at = ''
                 RETURNING id, CAST(username AS TEXT) AS username, CAST(email AS TEXT) AS email,
                     is_admin <> 0 AS is_admin, email_verified_at"
            )
            .bind(id)
            .bind(email)
            .bind(now())
            .bind(changed),
            fetch_one
        )
        .context("update account email")?;
        if changed {
            for statement in [
                "DELETE FROM email_verifications WHERE user_id = $1 AND used_at IS NULL",
                "DELETE FROM password_resets WHERE user_id = $1 AND used_at IS NULL",
            ] {
                storage_query!(&mut tx, sqlx::query(statement).bind(id), execute)
                    .context("revoke pending links for previous email address")?;
            }
        }
        tx.commit().await.context("commit account email change")?;
        Ok(updated)
    }

    pub async fn change_account_password(
        &self,
        id: i64,
        VerifiedPassword(checked): VerifiedPassword,
        password: BrowserPasswordHash,
        current_session: Option<&str>,
    ) -> Result<()> {
        ensure!(checked.id == id, AccountMutationRejected::InvalidPassword);
        let mut tx = self.begin_storage_transaction().await?;
        let admin: bool = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE users SET password_hash = $3, updated_at = $4
                 WHERE id = $1 AND password_hash = $2 AND deleted_at = '' AND retired_at = ''
                 RETURNING is_admin <> 0"
            )
            .bind(id)
            .bind(&checked.password_hash)
            .bind(password.as_str())
            .bind(now()),
            fetch_optional
        )
        .context("update account password")?
        .ok_or(AccountMutationRejected::InvalidPassword)?;
        require_account_writes(&mut tx, admin).await?;
        storage_query!(
            &mut tx,
            sqlx::query(
                "DELETE FROM sessions
                 WHERE user_id = $1 AND (CAST($2 AS TEXT) IS NULL OR token <> $2)"
            )
            .bind(id)
            .bind(current_session),
            execute
        )
        .context("revoke other sessions after password change")?;
        for statement in [
            "DELETE FROM password_resets WHERE user_id = $1 AND used_at IS NULL",
            "DELETE FROM auth_challenges WHERE user_id = $1 AND kind IN ('totp-login', 'ldap-totp-login')",
        ] {
            storage_query!(&mut tx, sqlx::query(statement).bind(id), execute)
                .context("revoke pending account recovery and login challenges")?;
        }
        tx.commit().await.context("commit account password change")
    }
}

async fn require_account_writes(tx: &mut UploadTransaction, admin: bool) -> Result<()> {
    if !admin {
        let maintenance: bool = storage_query!(tx, sqlx::query_scalar(MAINTENANCE), fetch_one)?;
        ensure!(!maintenance, AccountMutationRejected::Maintenance);
    }
    Ok(())
}
