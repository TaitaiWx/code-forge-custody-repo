use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};

use crate::{
    BrowserCredentialProof, Pool, Store,
    browser_totp::sha256_hex,
    lfs_write::{UploadTransaction, storage_query},
};

use super::{PasskeyError, verified_browser};

const REGISTRATION: &str = "passkey-registration-rust";
const LOGIN: &str = "passkey-login-rust";
const TTL: SignedDuration = SignedDuration::from_mins(5);
const SAVE: &str =
    "INSERT INTO auth_challenges (token_hash, kind, binding, user_id, payload, expires_at_ms)
    VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (kind, binding) DO UPDATE SET
    token_hash = excluded.token_hash, user_id = excluded.user_id, payload = excluded.payload,
    expires_at_ms = excluded.expires_at_ms";

impl Store {
    pub async fn save_passkey_registration(
        &self,
        session: &str,
        proof: &BrowserCredentialProof,
        origin: &str,
        token: &str,
        payload: &str,
    ) -> Result<(), PasskeyError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin passkey registration challenge")?;
        let browser = verified_browser(&mut tx, session, proof).await?;
        storage_query!(
            &mut tx,
            sqlx::query(SAVE)
                .bind(sha256_hex(token))
                .bind(REGISTRATION)
                .bind(browser_binding(origin, session))
                .bind(browser.identity.id)
                .bind(payload)
                .bind((Timestamp::now() + TTL).as_millisecond()),
            execute
        )
        .context("save passkey registration challenge")?;
        tx.commit()
            .await
            .context("commit passkey registration challenge")?;
        Ok(())
    }

    pub async fn save_passkey_login(
        &self,
        browser: &str,
        token: &str,
        payload: &str,
    ) -> Result<()> {
        self.require_write_access()?;
        let hash = sha256_hex(token);
        let expires = (Timestamp::now() + TTL).as_millisecond();
        macro_rules! save {
            ($pool:ident) => {
                sqlx::query(SAVE)
                    .bind(&hash)
                    .bind(LOGIN)
                    .bind(browser)
                    .bind(None::<i64>)
                    .bind(payload)
                    .bind(expires)
                    .execute($pool)
                    .await
                    .map(|_| ())
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => save!(pool),
            Pool::Postgres(pool) => save!(pool),
        }
        .context("save passkey login challenge")
    }

    pub async fn consume_passkey_registration(
        &self,
        user_id: i64,
        session: &str,
        origin: &str,
        token: &str,
    ) -> Result<Option<String>> {
        self.consume_passkey_challenge(
            REGISTRATION,
            &browser_binding(origin, session),
            token,
            Some(user_id),
        )
        .await
    }

    pub async fn consume_passkey_login(
        &self,
        browser: &str,
        token: &str,
    ) -> Result<Option<String>> {
        self.consume_passkey_challenge(LOGIN, browser, token, None)
            .await
    }

    async fn consume_passkey_challenge(
        &self,
        kind: &str,
        binding: &str,
        token: &str,
        user_id: Option<i64>,
    ) -> Result<Option<String>> {
        self.require_write_access()?;
        let hash = sha256_hex(token);
        let cutoff = Timestamp::now().as_millisecond();
        let sql = "DELETE FROM auth_challenges WHERE token_hash = $1 AND kind = $2 AND binding = $3
            AND (user_id = $4 OR (user_id IS NULL AND CAST($4 AS BIGINT) IS NULL)) AND expires_at_ms > $5 RETURNING payload";
        macro_rules! claim {
            ($pool:ident) => {
                sqlx::query_scalar(sql)
                    .bind(&hash)
                    .bind(kind)
                    .bind(binding)
                    .bind(user_id)
                    .bind(cutoff)
                    .fetch_optional($pool)
                    .await
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => claim!(pool),
            Pool::Postgres(pool) => claim!(pool),
        }
        .context("consume passkey challenge")
    }
}

fn browser_binding(origin: &str, session: &str) -> String {
    sha256_hex(&format!("{origin}\0{session}"))
}
