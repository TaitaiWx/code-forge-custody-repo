use anyhow::{Context, Result};
use serde::Serialize;

use crate::{
    AccountCredential, Identity, Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    pull_requests::seconds,
};

#[derive(Serialize, sqlx::FromRow)]
pub struct AccountGpgKey {
    id: i64,
    key_id: String,
    fingerprint: String,
    emails: String,
    #[serde(serialize_with = "seconds")]
    created_at: String,
}

pub struct NewGpgKey<'a> {
    pub key_id: &'a str,
    pub fingerprint: &'a str,
    pub armored: &'a str,
    pub emails: &'a str,
    pub handles: &'a [String],
}

#[derive(sqlx::FromRow)]
pub struct VerificationKey {
    pub id: i64,
    pub public_key: String,
}

impl Store {
    pub async fn account_gpg_keys(
        &self,
        actor: i64,
        credential: AccountCredential<'_>,
    ) -> Result<Vec<AccountGpgKey>> {
        let mut tx = self
            .begin_account_preference_read(actor, credential)
            .await?;
        let keys = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT id, key_id, fingerprint, emails, created_at FROM gpg_keys
                 WHERE user_id = $1 ORDER BY created_at DESC, id DESC"
            )
            .bind(actor),
            fetch_all
        )?;
        tx.commit().await?;
        Ok(keys)
    }

    pub async fn add_gpg_key(
        &self,
        actor: &Identity,
        credential: AccountCredential<'_>,
        key: NewGpgKey<'_>,
    ) -> Result<Option<i64>> {
        let mut tx = self
            .begin_account_preference_change(actor, credential)
            .await?;
        let id: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "INSERT INTO gpg_keys (user_id, key_id, fingerprint, public_key, emails, created_at)
                 VALUES ($1, $2, $3, $4, $5, $6)
                 ON CONFLICT (fingerprint) DO NOTHING RETURNING id"
            )
            .bind(actor.id)
            .bind(key.key_id)
            .bind(key.fingerprint)
            .bind(key.armored)
            .bind(key.emails)
            .bind(now()),
            fetch_optional
        )?;
        let Some(id) = id else { return Ok(None) };
        let select = tx.locking_sql(
            "SELECT $1, value FROM json_each($2)",
            "SELECT $1, jsonb_array_elements_text(CAST($2 AS jsonb))",
        );
        let sql = format!("INSERT INTO gpg_key_issuers (gpg_key_id, handle) {select}");
        let handles = serde_json::to_string(key.handles)?;
        storage_query!(
            &mut tx,
            sqlx::query(sqlx::AssertSqlSafe(sql)).bind(id).bind(handles),
            execute
        )
        .context("index OpenPGP signing key identifiers")?;
        tx.commit().await?;
        Ok(Some(id))
    }

    pub async fn remove_gpg_key(
        &self,
        actor: &Identity,
        credential: AccountCredential<'_>,
        id: i64,
    ) -> Result<bool> {
        let mut tx = self
            .begin_account_preference_change(actor, credential)
            .await?;
        let deleted: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar("DELETE FROM gpg_keys WHERE user_id = $1 AND id = $2 RETURNING id")
                .bind(actor.id)
                .bind(id),
            fetch_optional
        )?;
        tx.commit().await?;
        Ok(deleted.is_some())
    }

    pub async fn indexed_gpg_keys(
        &self,
        handles: &[String],
        after_id: i64,
        max_bytes: i64,
        limit: i64,
    ) -> Result<Vec<VerificationKey>> {
        let handles = serde_json::to_string(handles)?;
        macro_rules! page {
            ($pool:ident, $identifiers:literal, $size:literal) => {
                sqlx::query_as(concat!(
                    "SELECT k.id, k.public_key
                     FROM gpg_keys k JOIN (
                         SELECT DISTINCT gpg_key_id FROM gpg_key_issuers
                         WHERE handle IN (",
                    $identifiers,
                    ")
                     ) m ON m.gpg_key_id = k.id
                     WHERE k.id > $2 AND ",
                    $size,
                    " <= $3 ORDER BY k.id LIMIT $4"
                ))
                .bind(handles)
                .bind(after_id)
                .bind(max_bytes)
                .bind(limit)
                .fetch_all($pool)
                .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => page!(
                pool,
                "SELECT value FROM json_each($1)",
                "length(CAST(k.public_key AS BLOB))"
            ),
            Pool::Postgres(pool) => {
                page!(
                    pool,
                    "SELECT jsonb_array_elements_text(CAST($1 AS jsonb))",
                    "octet_length(k.public_key)"
                )
            }
        }
        .context("find indexed OpenPGP verification keys")
    }

    pub async fn legacy_gpg_keys(
        &self,
        after_id: i64,
        max_bytes: i64,
        limit: i64,
    ) -> Result<Vec<VerificationKey>> {
        // Old installations and the compatibility Go server do not write
        // subkey identifiers. Include their certificates in bounded pages.
        macro_rules! page {
            ($pool:ident, $size:literal) => {
                sqlx::query_as(concat!(
                    "SELECT k.id, k.public_key FROM gpg_keys k WHERE k.id > $1 AND ",
                    $size,
                    " <= $2 AND NOT EXISTS (
                          SELECT 1 FROM gpg_key_issuers i WHERE i.gpg_key_id = k.id
                      ) ORDER BY k.id LIMIT $3"
                ))
                .bind(after_id)
                .bind(max_bytes)
                .bind(limit)
                .fetch_all($pool)
                .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => page!(pool, "length(CAST(k.public_key AS BLOB))"),
            Pool::Postgres(pool) => page!(pool, "octet_length(k.public_key)"),
        }
        .context("find legacy OpenPGP verification keys")
    }
}
