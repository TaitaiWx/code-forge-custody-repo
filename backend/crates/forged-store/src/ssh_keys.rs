use anyhow::{Context, Result};

use crate::{
    AccountCredential, Pool, Store,
    account_credentials::lock_account_credential,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

const ACTIVE_ACCOUNT: &str =
    "SELECT id FROM users WHERE id = $1 AND deleted_at = '' AND retired_at = ''";
const WRITABLE_ACCOUNT: &str = "AND (is_admin <> 0 OR NOT EXISTS (
    SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0))";

#[derive(sqlx::FromRow)]
pub struct AccountSshKey {
    pub id: i64,
    pub title: String,
    pub fingerprint: String,
    pub public_key: String,
    pub created_at: String,
    pub last_used_at: Option<String>,
}

impl Store {
    pub async fn account_ssh_keys(&self, user_id: i64) -> Result<Vec<AccountSshKey>> {
        let sql = format!(
            "SELECT id, title, fingerprint, public_key, created_at, last_used_at FROM ssh_keys
             WHERE user_id IN ({ACTIVE_ACCOUNT}) ORDER BY created_at DESC, id DESC"
        );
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
        .context("list account SSH keys")
    }

    pub async fn add_account_ssh_key(
        &self,
        user_id: i64,
        credential: AccountCredential<'_>,
        title: &str,
        fingerprint: &str,
        public_key: &str,
    ) -> Result<Option<i64>> {
        let mut tx = self.begin_storage_transaction().await?;
        if !lock_account_credential(&mut tx, user_id, credential).await? {
            return Ok(None);
        }
        let sql = format!(
            "INSERT INTO ssh_keys (user_id, title, fingerprint, public_key, created_at)
             SELECT account.id, $2, $3, $4, $5 FROM ({ACTIVE_ACCOUNT} {WRITABLE_ACCOUNT}) account
             WHERE account.id = $1
             ON CONFLICT(fingerprint) DO NOTHING RETURNING id"
        );
        let at = now();
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(user_id)
                .bind(title)
                .bind(fingerprint)
                .bind(public_key)
                .bind(&at),
            fetch_optional
        )
        .context("save account SSH key")?;
        tx.commit().await.context("commit account SSH key")?;
        Ok(id)
    }

    pub async fn delete_account_ssh_key(
        &self,
        user_id: i64,
        credential: AccountCredential<'_>,
        key_id: i64,
    ) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        if !lock_account_credential(&mut tx, user_id, credential).await? {
            return Ok(false);
        }
        let sql = format!(
            "DELETE FROM ssh_keys WHERE user_id IN ({ACTIVE_ACCOUNT} {WRITABLE_ACCOUNT})
             AND id = $2 RETURNING id"
        );
        let deleted = storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
                .bind(user_id)
                .bind(key_id),
            fetch_optional
        )
        .context("delete account SSH key")?;
        tx.commit().await.context("commit SSH key removal")?;
        Ok(deleted.is_some())
    }
}
