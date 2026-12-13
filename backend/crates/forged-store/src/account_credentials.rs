use anyhow::{Context, Result};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Serialize, Serializer};
use sha2::{Digest, Sha256};

use crate::{
    Identity, Pool, Store,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

pub const PERSONAL_ACCESS_TOKEN_PREFIX: &str = "forged_pat_";

#[derive(Clone, Copy)]
pub struct TokenScopes {
    pub ssh: bool,
    pub admin: bool,
    pub read_repo: Option<i64>,
}

impl TokenScopes {
    pub fn parse(value: &str) -> Option<Self> {
        if let Some(value) = value.strip_prefix("git:read:") {
            let id = value.parse::<i64>().ok()?;
            return (id > 0).then_some(Self {
                ssh: false,
                admin: false,
                read_repo: Some(id),
            });
        }
        let (mut repo, mut ssh, mut admin) = (false, false, false);
        for scope in value.split(',').map(str::trim) {
            match scope {
                "repo" => repo = true,
                "account:ssh" => ssh = true,
                "admin" => admin = true,
                _ => return None,
            }
        }
        repo.then_some(Self {
            ssh,
            admin,
            read_repo: None,
        })
    }

    fn canonical(self) -> String {
        if let Some(repo) = self.read_repo {
            return format!("git:read:{repo}");
        }
        match (self.ssh, self.admin) {
            (false, false) => "repo",
            (true, false) => "repo,account:ssh",
            (false, true) => "repo,admin",
            (true, true) => "repo,account:ssh,admin",
        }
        .to_owned()
    }
}

pub enum AccountCredential<'a> {
    BrowserSession(&'a str),
    PersonalToken(&'a [u8]),
}

const ACTIVE_ACCOUNT: &str =
    "SELECT id FROM users WHERE id = $1 AND deleted_at = '' AND retired_at = ''";
const WRITABLE_ACCOUNT: &str = "AND (is_admin <> 0 OR NOT EXISTS (
    SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0))";
const SESSION_ID: &str = "substr(token, 1, CASE
    WHEN length(token) > 8 THEN 8
    WHEN length(token) > 0 THEN length(token) - 1
    ELSE 0 END)";
const TOKEN_COLUMNS: &str = "id, name, scopes, created_at, last_used_at, expires_at";

#[derive(Serialize, sqlx::FromRow)]
pub struct AccountSession {
    id: String,
    current: bool,
    ip: String,
    user_agent: String,
    #[serde(serialize_with = "seconds")]
    created_at: String,
    #[serde(serialize_with = "seconds")]
    last_seen_at: String,
    #[serde(serialize_with = "seconds")]
    expires_at: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct AccountLogin {
    id: i64,
    user_id: i64,
    #[serde(serialize_with = "login_timestamp")]
    ts: String,
    ip: String,
    user_agent: String,
    method: String,
    success: bool,
    #[serde(skip_serializing_if = "String::is_empty")]
    fail_reason: String,
}

#[derive(Serialize, sqlx::FromRow)]
pub struct PersonalAccessToken {
    id: i64,
    name: String,
    scopes: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    expires_at: Option<i64>,
    #[serde(serialize_with = "seconds")]
    created_at: String,
    #[serde(
        skip_serializing_if = "Option::is_none",
        serialize_with = "optional_seconds"
    )]
    last_used_at: Option<String>,
}

macro_rules! for_pool {
    ($store:expr, |$pool:ident| $query:expr) => {
        match &$store.pool {
            Pool::Sqlite($pool) => $query,
            Pool::Postgres($pool) => $query,
        }
    };
}

impl Store {
    pub async fn list_account_sessions(
        &self,
        user_id: i64,
        current: Option<&str>,
    ) -> Result<Vec<AccountSession>> {
        let sql = format!(
            "SELECT {SESSION_ID} AS id, COALESCE(token = $2, FALSE) AS current,
                    COALESCE(ip, '') AS ip, COALESCE(user_agent, '') AS user_agent,
                    created_at, COALESCE(last_seen_at, '') AS last_seen_at, expires_at
             FROM sessions WHERE user_id IN ({ACTIVE_ACCOUNT})
                AND rtrim(expires_at, 'Z') > $3
             ORDER BY rtrim(COALESCE(last_seen_at, created_at), 'Z') DESC, token"
        );
        // Stored timestamps may omit trailing fractional zeros; stripping
        // the UTC suffix preserves chronological lexicographic ordering.
        let cutoff = now();
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(user_id)
            .bind(current)
            .bind(cutoff.trim_end_matches('Z'))
            .fetch_all(pool)
            .await)
        .context("list account sessions")
    }

    pub async fn revoke_account_session(
        &self,
        user_id: i64,
        prefix: &str,
    ) -> Result<Option<String>> {
        let mut tx = self.begin_storage_transaction().await?;
        // Select and delete in one statement. Multiple matching sessions make
        // the abbreviated ID ambiguous, and neither session should be deleted.
        let sql = format!(
            "WITH matching AS (
                 SELECT token FROM sessions
                 WHERE user_id = $1 AND substr(token, 1, length($2)) = $2
                   AND rtrim(expires_at, 'Z') > $3
                 LIMIT 2
             )
             DELETE FROM sessions
             WHERE user_id IN ({ACTIVE_ACCOUNT} {WRITABLE_ACCOUNT})
               AND token = (SELECT min(token) FROM matching HAVING count(*) = 1)
             RETURNING {SESSION_ID} AS id"
        );
        let cutoff = now();
        let id = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(user_id)
                .bind(prefix)
                .bind(cutoff.trim_end_matches('Z')),
            fetch_optional
        )
        .context("revoke account session")?;
        tx.commit().await?;
        Ok(id)
    }

    pub async fn revoke_other_account_sessions(
        &self,
        user_id: i64,
        current: Option<&str>,
    ) -> Result<u64> {
        let mut tx = self.begin_storage_transaction().await?;
        let sql = format!(
            "DELETE FROM sessions WHERE user_id IN ({ACTIVE_ACCOUNT} {WRITABLE_ACCOUNT})
                AND token <> COALESCE($2, '')"
        );
        macro_rules! revoke {
            ($tx:expr) => {
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .bind(user_id)
                    .bind(current)
                    .execute(&mut **$tx)
                    .await
                    .map(|result| result.rows_affected())
            };
        }
        let count = match &mut tx {
            UploadTransaction::Sqlite(tx) => revoke!(tx),
            UploadTransaction::Postgres(tx) => revoke!(tx),
        }
        .context("revoke other account sessions")?;
        tx.commit().await?;
        Ok(count)
    }

    pub async fn list_account_login_history(
        &self,
        user_id: i64,
        limit: i64,
    ) -> Result<Vec<AccountLogin>> {
        let limit = if (1..=200).contains(&limit) {
            limit
        } else {
            50
        };
        let sql = format!(
            "SELECT id, user_id, ts, ip, user_agent, method, success <> 0 AS success,
                    COALESCE(fail_reason, '') AS fail_reason
             FROM login_history WHERE user_id IN ({ACTIVE_ACCOUNT}) ORDER BY id DESC LIMIT $2"
        );
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(user_id)
            .bind(limit)
            .fetch_all(pool)
            .await)
        .context("list account login history")
    }

    pub async fn list_personal_access_tokens(
        &self,
        user_id: i64,
    ) -> Result<Vec<PersonalAccessToken>> {
        let sql = format!(
            "SELECT {TOKEN_COLUMNS} FROM tokens WHERE user_id IN ({ACTIVE_ACCOUNT})
             ORDER BY rtrim(created_at, 'Z') DESC, id DESC"
        );
        for_pool!(self, |pool| sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(user_id)
            .fetch_all(pool)
            .await)
        .context("list personal access tokens")
    }

    pub async fn create_personal_access_token(
        &self,
        user_id: i64,
        name: &str,
        scopes: TokenScopes,
        expires_at: Option<i64>,
        plaintext: &str,
        session: &str,
    ) -> Result<Option<PersonalAccessToken>> {
        let mut tx = self.begin_storage_transaction().await?;
        let lock = tx.locking_sql("", " FOR NO KEY UPDATE");
        let admin = if scopes.admin {
            " AND is_admin <> 0"
        } else {
            ""
        };
        let account = format!("{ACTIVE_ACCOUNT} {WRITABLE_ACCOUNT}{admin}{lock}");
        let active: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(account)).bind(user_id),
            fetch_optional
        )
        .context("lock personal token account")?;
        if active.is_none() {
            return Ok(None);
        }
        if !lock_account_credential(&mut tx, user_id, AccountCredential::BrowserSession(session))
            .await?
        {
            return Ok(None);
        }
        let sql = format!(
            "INSERT INTO tokens (user_id, name, token_hash, scopes, created_at, expires_at)
             VALUES ($1, $2, $3, $4, $5, $6) RETURNING {TOKEN_COLUMNS}"
        );
        let hash = hex::encode(Sha256::digest(plaintext));
        let token = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(user_id)
                .bind(name)
                .bind(&hash)
                .bind(scopes.canonical())
                .bind(now())
                .bind(expires_at),
            fetch_optional
        )
        .context("create personal access token")?;
        tx.commit().await?;
        Ok(token)
    }

    pub async fn delete_personal_access_token(&self, user_id: i64, id: i64) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        let sql = format!(
            "DELETE FROM tokens WHERE user_id IN ({ACTIVE_ACCOUNT} {WRITABLE_ACCOUNT})
             AND id = $2 RETURNING id"
        );
        let deleted = storage_query!(
            &mut tx,
            sqlx::query_scalar::<_, i64>(sqlx::AssertSqlSafe(sql))
                .bind(user_id)
                .bind(id),
            fetch_optional
        )
        .context("delete personal access token")?;
        tx.commit().await?;
        Ok(deleted.is_some())
    }

    pub async fn record_account_audit(
        &self,
        actor: &Identity,
        action: &str,
        ip: &str,
        user_agent: &str,
        detail: &str,
    ) -> Result<()> {
        self.require_write_access()?;
        let sql = "INSERT INTO audit_events
            (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
            VALUES ($1, $2, $3, $4, 'user', $2, $3, $5, $6, $7)";
        for_pool!(self, |pool| sqlx::query(sql)
            .bind(now())
            .bind(actor.id)
            .bind(&actor.username)
            .bind(action)
            .bind(ip)
            .bind(user_agent)
            .bind(detail)
            .execute(pool)
            .await
            .map(|_| ()))
        .context("record account audit event")
    }
}

pub(crate) async fn lock_account_credential(
    tx: &mut UploadTransaction,
    user_id: i64,
    issuer: AccountCredential<'_>,
) -> Result<bool> {
    let lock = tx.locking_sql("", " FOR SHARE");
    account_credential_matches(tx, user_id, issuer, lock).await
}

pub(crate) async fn read_account_credential(
    tx: &mut UploadTransaction,
    user_id: i64,
    credential: AccountCredential<'_>,
) -> Result<bool> {
    account_credential_matches(tx, user_id, credential, "").await
}

async fn account_credential_matches(
    tx: &mut UploadTransaction,
    user_id: i64,
    credential: AccountCredential<'_>,
    lock: &str,
) -> Result<bool> {
    let matched: Option<i64> = match credential {
        AccountCredential::BrowserSession(token) => {
            let at = now();
            let sql = format!(
                "SELECT user_id FROM sessions
                 WHERE user_id = $1 AND token = $2 AND rtrim(expires_at, 'Z') > $3{lock}"
            );
            storage_query!(
                &mut *tx,
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(user_id)
                    .bind(token)
                    .bind(at.trim_end_matches('Z')),
                fetch_optional
            )
        }
        AccountCredential::PersonalToken(plaintext) => {
            let hash = hex::encode(Sha256::digest(plaintext));
            let sql =
                format!("SELECT user_id FROM tokens WHERE user_id = $1 AND token_hash = $2 AND (expires_at IS NULL OR expires_at > $3){lock}");
            storage_query!(
                &mut *tx,
                sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                    .bind(user_id)
                    .bind(&hash)
                    .bind(Utc::now().timestamp()),
                fetch_optional
            )
        }
    }
    .context("revalidate account credential")?;
    Ok(matched.is_some())
}

const ZERO_TIME: &str = "0001-01-01T00:00:00Z";

fn format_seconds(value: &str) -> String {
    DateTime::parse_from_rfc3339(value)
        .map(|value| value.to_rfc3339_opts(SecondsFormat::Secs, true))
        .unwrap_or_else(|_| ZERO_TIME.to_owned())
}

fn seconds<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    serializer.serialize_str(&format_seconds(value))
}

fn optional_seconds<S: Serializer>(
    value: &Option<String>,
    serializer: S,
) -> Result<S::Ok, S::Error> {
    value.as_deref().map(format_seconds).serialize(serializer)
}

fn login_timestamp<S: Serializer>(value: &str, serializer: S) -> Result<S::Ok, S::Error> {
    let Ok(value) = DateTime::parse_from_rfc3339(value) else {
        return serializer.serialize_str(ZERO_TIME);
    };
    let value = value
        .with_timezone(&Utc)
        .format("%Y-%m-%dT%H:%M:%S%.9f")
        .to_string();
    serializer.serialize_str(&format!(
        "{}Z",
        value.trim_end_matches('0').trim_end_matches('.')
    ))
}
