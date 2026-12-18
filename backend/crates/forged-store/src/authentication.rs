use anyhow::{Context, Result};
use argon2::{
    Argon2,
    password_hash::{PasswordHash, PasswordVerifier},
};
use jiff::{SignedDuration, Timestamp};
use sha2::{Digest, Sha256};
use std::{collections::HashMap, sync::Arc};

use crate::{Access, PERSONAL_ACCESS_TOKEN_PREFIX, Pool, Store, TokenScopes};

pub(crate) const ACTIVE_IDENTITY: &str =
    "SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
            u.is_admin <> 0 AS is_admin, u.email_verified_at
     FROM users u";
pub(crate) const ACTIVE_USER: &str = "u.deleted_at = '' AND u.retired_at = ''";
const USE_UPDATE_INTERVAL: SignedDuration = SignedDuration::from_mins(5);
const USE_UPDATE_TIMEOUT: std::time::Duration = std::time::Duration::from_millis(250);

#[derive(sqlx::FromRow)]
pub(super) struct TokenViewer {
    #[sqlx(flatten)]
    identity: Identity,
    token_hash: String,
    scopes: String,
    seen_at: Option<String>,
    expires_at: Option<i64>,
}

pub(super) type PendingTokens =
    forged_concurrency::InFlight<(), String, Arc<HashMap<String, TokenViewer>>, sqlx::Error>;

#[derive(Clone, Copy, Hash, PartialEq, Eq)]
pub(crate) enum Usage {
    PersonalToken,
    Session,
    RegistryToken,
}

pub(super) type PendingUsage =
    forged_concurrency::InFlight<(Usage, String), String, (), sqlx::Error>;

impl Usage {
    fn update(self, requested: &str) -> String {
        let (table, column, key) = match self {
            Self::PersonalToken => ("tokens", "last_used_at", "token_hash"),
            Self::Session => ("sessions", "last_seen_at", "token"),
            Self::RegistryToken => ("registry_tokens", "last_used_at", "token_hash"),
        };
        format!(
            "UPDATE {table} SET {column} = $1 WHERE {key} IN (SELECT value FROM {requested})
                 AND COALESCE({column}, '') = $3"
        )
    }
}

#[derive(Clone, sqlx::FromRow)]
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
                    .fetch_optional(&pool.snapshot_pool())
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
        let viewers = crate::snapshot_read!(self, tokens, (), digest.clone(), conn, hashes, {
            let (requested, input) = self.requested_values("$1", &hashes)?;
            let sql = format!(
                "SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
                    u.is_admin <> 0 AS is_admin, u.email_verified_at, t.token_hash, t.scopes,
                    t.last_used_at AS seen_at, t.expires_at
                 FROM users u JOIN tokens t ON t.user_id = u.id
                 WHERE t.token_hash IN (SELECT value FROM {requested})
                 AND (t.expires_at IS NULL OR t.expires_at > $2) AND {ACTIVE_USER}"
            );
            let rows: Vec<TokenViewer> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(input)
                .bind(Timestamp::now().as_second())
                .fetch_all(&mut *conn)
                .await?;
            Ok(Arc::new(
                rows.into_iter()
                    .map(|mut row| (std::mem::take(&mut row.token_hash), row))
                    .collect(),
            ))
        })?;
        let Some(viewer) = viewers.get(&digest) else {
            return Ok(None);
        };
        let Some(scopes) = TokenScopes::parse(&viewer.scopes) else {
            return Ok(None);
        };
        if viewer
            .expires_at
            .is_some_and(|expiry| expiry <= Timestamp::now().as_second())
        {
            return Ok(None);
        }
        let mut identity = viewer.identity.clone();
        identity.is_admin &= scopes.admin;
        self.record_credential_use(Usage::PersonalToken, &digest, viewer.seen_at.as_deref())
            .await;
        Ok(Some((identity, scopes)))
    }

    pub async fn identity_for_session(&self, session: &str) -> Result<Option<Identity>> {
        #[derive(sqlx::FromRow)]
        struct Session {
            #[sqlx(flatten)]
            identity: Identity,
            expires_at: String,
            last_seen_at: Option<String>,
        }
        let key: [u8; 32] = Sha256::digest(session.as_bytes()).into();
        Ok(crate::snapshot_read!(self, sessions, key, (), conn, _, {
            let sql = format!(
                "SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
                    u.is_admin <> 0 AS is_admin, u.email_verified_at, s.expires_at, s.last_seen_at
             FROM sessions s JOIN users u ON u.id = s.user_id
             WHERE s.token = $1 AND {ACTIVE_USER}"
            );
            let result: Option<Session> = sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(session)
                .fetch_optional(&mut *conn)
                .await?;
            drop(conn);
            let Some(row) = result.filter(|row| {
                row.expires_at
                    .parse::<Timestamp>()
                    .is_ok_and(|expires| expires >= Timestamp::now())
            }) else {
                return Ok(None);
            };
            self.record_credential_use(Usage::Session, session, row.last_seen_at.as_deref())
                .await;
            Ok(Some(row.identity))
        })?)
    }

    pub(crate) async fn record_credential_use(
        &self,
        usage: Usage,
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
        let previous = previous.unwrap_or_default();
        let scope = (usage, previous.to_owned());
        let update = async {
            macro_rules! update_usage {
                ($pool:expr) => {
                    self.pending_reads
                        .usage
                        .execute(
                            scope,
                            selector.to_owned(),
                            $pool.acquire(),
                            |mut conn, keys| async move {
                                let (requested, input) = self.requested_values("$2", &keys)?;
                                sqlx::query(sqlx::AssertSqlSafe(usage.update(&requested)))
                                    .bind(crate::catalog::now())
                                    .bind(input)
                                    .bind(previous)
                                    .execute(&mut *conn)
                                    .await
                                    .map(|_| ())
                            },
                        )
                        .await
                };
            }
            match &self.pool {
                Pool::Sqlite(pool) => update_usage!(pool),
                Pool::Postgres(pool) => update_usage!(pool.current()),
            }
        };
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
