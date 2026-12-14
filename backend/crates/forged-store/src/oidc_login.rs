use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};

use crate::{Pool, Store, browser_totp::sha256_hex};

#[derive(Serialize, Deserialize)]
pub struct OidcLoginState {
    pub provider_tag: String,
    pub redirect_uri: String,
    pub nonce: String,
    pub code_verifier: String,
    pub return_to: String,
}

impl Store {
    pub async fn save_oidc_login(
        &self,
        name: &str,
        state: &str,
        browser: &str,
        pending: &OidcLoginState,
    ) -> Result<()> {
        self.require_write_access()?;
        let token = sha256_hex(state);
        let binding = oidc_binding(name, browser);
        let payload = serde_json::to_string(pending)?;
        let expires = (Timestamp::now() + SignedDuration::from_mins(5)).as_millisecond();
        let sql = "INSERT INTO auth_challenges (token_hash, kind, binding, payload, expires_at_ms)
            VALUES ($1, 'oidc-login-rust', $2, $3, $4)
            ON CONFLICT(kind, binding) DO UPDATE SET token_hash = excluded.token_hash,
               payload = excluded.payload, expires_at_ms = excluded.expires_at_ms";
        macro_rules! write {
            ($pool:ident) => {
                sqlx::query(sql)
                    .bind(&token)
                    .bind(&binding)
                    .bind(&payload)
                    .bind(expires)
                    .execute($pool)
                    .await
                    .map(|_| ())
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => write!(pool),
            Pool::Postgres(pool) => write!(pool),
        }
        .context("save browser OIDC challenge")
    }

    pub async fn consume_oidc_login(
        &self,
        name: &str,
        state: &str,
        browser: &str,
    ) -> Result<Option<OidcLoginState>> {
        self.require_write_access()?;
        let token = sha256_hex(state);
        let binding = oidc_binding(name, browser);
        let cutoff = Timestamp::now().as_millisecond();
        let sql = "DELETE FROM auth_challenges WHERE token_hash = $1 AND kind = 'oidc-login-rust'
            AND binding = $2 AND expires_at_ms > $3 RETURNING payload";
        macro_rules! claim {
            ($pool:ident) => {
                sqlx::query_scalar(sql)
                    .bind(&token)
                    .bind(&binding)
                    .bind(cutoff)
                    .fetch_optional($pool)
                    .await
            };
        }
        let payload: Option<String> = match &self.pool {
            Pool::Sqlite(pool) => claim!(pool),
            Pool::Postgres(pool) => claim!(pool),
        }
        .context("claim browser OIDC challenge")?;
        payload
            .map(|value| serde_json::from_str(&value))
            .transpose()
            .context("decode browser OIDC challenge")
    }
}

fn oidc_binding(name: &str, browser: &str) -> String {
    sha256_hex(&format!("{name}\0{browser}"))
}
