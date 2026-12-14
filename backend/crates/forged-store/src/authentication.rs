use anyhow::{Context, Result};
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordVerifier},
};
use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};

use crate::{Access, PERSONAL_ACCESS_TOKEN_PREFIX, Pool, Store, TokenScopes};

pub(crate) const ACTIVE_IDENTITY: &str =
    "SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
            u.is_admin <> 0 AS is_admin, u.email_verified_at
     FROM users u";
pub(crate) const ACTIVE_USER: &str = "u.deleted_at = '' AND u.retired_at = ''";
const USE_UPDATE_INTERVAL: SignedDuration = SignedDuration::from_mins(5);
const USE_UPDATE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

#[derive(sqlx::FromRow)]
pub struct Identity {
    pub id: i64,
    pub username: String,
    pub email: String,
    pub is_admin: bool,
    pub(crate) email_verified_at: Option<String>,
}

impl Identity {
    pub fn email_verified(&self) -> bool {
        self.email_verified_at
            .as_deref()
            .is_some_and(|value| value.parse::<Timestamp>().is_ok())
    }
}

#[derive(sqlx::FromRow)]
pub struct LocalPassword {
    pub(crate) id: i64,
    pub(crate) password_hash: String,
}

pub struct VerifiedPassword(pub(crate) LocalPassword);

impl LocalPassword {
    pub fn mask_unknown_account(secret: &[u8]) {
        // This valid PHC has a dummy digest so an unknown account takes the
        // same Argon2 work as a normal wrong password.
        let dummy = Self {
            id: 0,
            password_hash: "$argon2id$v=19$m=65536,t=2,p=1$AAAAAAAAAAAAAAAAAAAAAA$AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA".into(),
        };
        let _ = dummy.check(secret);
    }

    pub fn verify(self, secret: &[u8]) -> Option<VerifiedPassword> {
        if self.password_hash.is_empty() {
            Self::mask_unknown_account(secret);
            return None;
        }
        self.check(secret).then_some(VerifiedPassword(self))
    }

    fn check(&self, secret: &[u8]) -> bool {
        let Ok(hash) = PasswordHash::new(&self.password_hash) else {
            return false;
        };
        if hash.algorithm.as_str() != "argon2id"
            || hash.version != Some(19)
            || !matches!(hash.params.get_decimal("m"), Some(1..=1_048_576))
            || !matches!(hash.params.get_decimal("t"), Some(1..=16))
            || !matches!(hash.params.get_decimal("p"), Some(1..=255))
            || !hash
                .hash
                .is_some_and(|output| (16..=64).contains(&output.len()))
        {
            return false;
        }
        Argon2::default().verify_password(secret, &hash).is_ok()
    }
}

impl Store {
    pub async fn identity_for_ssh_key(&self, fingerprint: &str) -> Result<Option<Identity>> {
        let sql = format!(
            "{ACTIVE_IDENTITY} JOIN ssh_keys k ON k.user_id = u.id
             WHERE k.fingerprint = $1 AND {ACTIVE_USER}"
        );
        match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(fingerprint)
                    .fetch_optional(pool)
                    .await
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(fingerprint)
                    .fetch_optional(pool)
                    .await
            }
        }
        .context("authenticate SSH public key")
    }

    pub async fn record_ssh_key_use(&self, fingerprint: &str, user_id: i64) -> Result<()> {
        self.require_write_access()?;
        let at = crate::catalog::now();
        let sql = "UPDATE ssh_keys SET last_used_at = $1
            WHERE fingerprint = $2 AND user_id = $3
              AND (last_used_at IS NULL OR last_used_at < $1)";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query(sql)
                .bind(&at)
                .bind(fingerprint)
                .bind(user_id)
                .execute(pool)
                .await
                .map(|_| ()),
            Pool::Postgres(pool) => sqlx::query(sql)
                .bind(&at)
                .bind(fingerprint)
                .bind(user_id)
                .execute(pool)
                .await
                .map(|_| ()),
        }
        .context("record SSH key use")
    }

    pub async fn identity_for_token(&self, token: &[u8]) -> Result<Option<Identity>> {
        Ok(self
            .token_identity(token)
            .await?
            .filter(|(_, scopes)| scopes.read_repo.is_none())
            .map(|(actor, _)| actor))
    }

    pub async fn token_identity(&self, token: &[u8]) -> Result<Option<(Identity, TokenScopes)>> {
        if !token.starts_with(PERSONAL_ACCESS_TOKEN_PREFIX.as_bytes()) {
            return Ok(None);
        }
        let digest = hex::encode(Sha256::digest(token));
        #[derive(sqlx::FromRow)]
        struct TokenViewer {
            #[sqlx(flatten)]
            identity: Identity,
            scopes: String,
            seen_at: Option<String>,
        }
        let sql = format!(
            "SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
                    u.is_admin <> 0 AS is_admin, u.email_verified_at, t.scopes, t.last_used_at AS seen_at
             FROM users u JOIN tokens t ON t.user_id = u.id
             WHERE t.token_hash = $1 AND (t.expires_at IS NULL OR t.expires_at > $2) AND {ACTIVE_USER}"
        );
        let viewer: Option<TokenViewer> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(&digest)
                    .bind(Timestamp::now().as_second())
                    .fetch_optional(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(&digest)
                    .bind(Timestamp::now().as_second())
                    .fetch_optional(pool)
                    .await?
            }
        };
        if let Some(mut viewer) = viewer
            && let Some(scopes) = TokenScopes::parse(&viewer.scopes)
        {
            viewer.identity.is_admin &= scopes.admin;
            let sql = "UPDATE tokens SET last_used_at = $1
                WHERE token_hash = $2 AND COALESCE(last_used_at, '') = $3";
            self.record_credential_use(sql, &digest, viewer.seen_at.as_deref())
                .await;
            Ok(Some((viewer.identity, scopes)))
        } else {
            Ok(None)
        }
    }

    pub async fn identity_for_session(&self, session: &str) -> Result<Option<Identity>> {
        #[derive(sqlx::FromRow)]
        struct Session {
            #[sqlx(flatten)]
            identity: Identity,
            expires_at: String,
            last_seen_at: Option<String>,
        }
        let sql = format!(
            "SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
                    u.is_admin <> 0 AS is_admin, u.email_verified_at, s.expires_at, s.last_seen_at
             FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.token = $1 AND {ACTIVE_USER}"
        );
        let result: Option<Session> = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(session)
                    .fetch_optional(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(session)
                    .fetch_optional(pool)
                    .await?
            }
        };
        let Some(row) = result.filter(|row| {
            row.expires_at
                .parse::<Timestamp>()
                .is_ok_and(|expires| expires >= Timestamp::now())
        }) else {
            return Ok(None);
        };
        let sql = "UPDATE sessions SET last_seen_at = $1
            WHERE token = $2 AND COALESCE(last_seen_at, '') = $3";
        self.record_credential_use(sql, session, row.last_seen_at.as_deref())
            .await;
        Ok(Some(row.identity))
    }

    pub(crate) async fn record_credential_use(
        &self,
        sql: &'static str,
        selector: &str,
        previous: Option<&str>,
    ) {
        if self.access != Access::ReadWrite
            || previous
                .and_then(|timestamp| timestamp.parse::<Timestamp>().ok())
                .is_some_and(|timestamp| Timestamp::now() - timestamp < USE_UPDATE_INTERVAL)
        {
            return;
        }
        let now = crate::catalog::now();
        let update = async {
            macro_rules! update_usage {
                ($pool:expr) => {
                    sqlx::query(sql)
                        .bind(&now)
                        .bind(selector)
                        .bind(previous.unwrap_or_default())
                        .execute($pool)
                        .await
                        .map(|_| ())
                };
            }
            match &self.pool {
                Pool::Sqlite(pool) => update_usage!(pool),
                Pool::Postgres(pool) => update_usage!(pool),
            }
        };
        // Metadata is best effort and a busy database must not slow every
        // API request that presents a long-idle credential.
        let _ = tokio::time::timeout(USE_UPDATE_TIMEOUT, update).await;
    }

    pub async fn local_password(&self, username: &str) -> Result<Option<LocalPassword>> {
        let select = format!("SELECT u.id, u.password_hash FROM users u WHERE {ACTIVE_USER}");
        let row = match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(format!("{select} AND u.username = $1")))
                    .bind(username)
                    .fetch_optional(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(format!(
                    "{select} AND u.username = CAST($1 AS citext)"
                )))
                .bind(username)
                .fetch_optional(pool)
                .await?
            }
        };
        Ok(row)
    }

    pub async fn identity_for_checked_password(
        &self,
        VerifiedPassword(check): VerifiedPassword,
    ) -> Result<Option<Identity>> {
        let sql =
            format!("{ACTIVE_IDENTITY} WHERE u.id = $1 AND u.password_hash = $2 AND {ACTIVE_USER}");
        Ok(match &self.pool {
            Pool::Sqlite(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(check.id)
                    .bind(check.password_hash)
                    .fetch_optional(pool)
                    .await?
            }
            Pool::Postgres(pool) => {
                sqlx::query_as(sqlx::AssertSqlSafe(sql))
                    .bind(check.id)
                    .bind(check.password_hash)
                    .fetch_optional(pool)
                    .await?
            }
        })
    }
}
