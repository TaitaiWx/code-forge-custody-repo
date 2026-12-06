use anyhow::{Context, Result, anyhow};
use chrono::{DateTime, Duration, SecondsFormat, Utc};

use crate::{
    Identity, Pool, Store, VerifiedPassword,
    authentication::{ACTIVE_IDENTITY, ACTIVE_USER},
    browser_totp::stage_primary_totp,
    ldap_accounts::LdapTotpBinding,
    lfs_write::{UploadTransaction, storage_query},
};

const SESSION_TTL: Duration = Duration::days(30);

#[derive(Clone, Copy)]
pub struct LoginContext<'a> {
    pub ip: &'a str,
    pub user_agent: &'a str,
}

pub struct BrowserSession {
    pub token: String,
    pub expires_at: DateTime<Utc>,
    pub identity: Identity,
}

pub enum PasswordLogin {
    Session(BrowserSession),
    Totp(String),
    Invalid,
    FactorRequired(&'static str),
    Maintenance,
}

impl Store {
    pub async fn begin_password_login(
        &self,
        VerifiedPassword(checked): VerifiedPassword,
        info: LoginContext<'_>,
    ) -> Result<PasswordLogin> {
        let mut tx = self.begin_storage_transaction().await?;
        // Session issuance also updates the user row. Lock it before
        // rechecking the password and factor to serialize credential changes.
        let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
        let sql = format!(
            "{ACTIVE_IDENTITY} WHERE u.id = $1 AND u.password_hash = $2 AND {ACTIVE_USER}{lock}"
        );
        let identity: Option<Identity> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(checked.id)
                .bind(&checked.password_hash),
            fetch_optional
        )
        .context("recheck password before browser login")?;
        let Some(identity) = identity else {
            return Ok(PasswordLogin::Invalid);
        };
        let outcome =
            finish_primary_login(&mut tx, identity, &checked.password_hash, info, None).await?;
        tx.commit().await?;
        Ok(outcome)
    }

    pub async fn record_failed_password_login(
        &self,
        username: &str,
        info: LoginContext<'_>,
    ) -> Result<()> {
        self.require_write_access()?;
        let name = match &self.pool {
            Pool::Sqlite(_) => "$1",
            Pool::Postgres(_) => "CAST($1 AS citext)",
        };
        let sql = format!(
            "INSERT INTO login_history (user_id, ts, ip, user_agent, method, success, fail_reason)
             SELECT u.id, $2, $3, $4, 'password', 0, 'invalid credentials' FROM users u
             WHERE u.username = {name} AND {ACTIVE_USER}"
        );
        let at = crate::catalog::now();
        macro_rules! write {
            ($pool:expr) => {
                sqlx::query(sqlx::AssertSqlSafe(sql))
                    .bind(username)
                    .bind(&at)
                    .bind(info.ip)
                    .bind(info.user_agent)
                    .execute($pool)
                    .await
                    .map(|_| ())
            };
        }
        match &self.pool {
            Pool::Sqlite(pool) => write!(pool),
            Pool::Postgres(pool) => write!(pool),
        }
        .context("record failed password login")
    }

    pub async fn delete_browser_session(&self, token: &str) -> Result<()> {
        self.require_write_access()?;
        let sql = "DELETE FROM sessions WHERE token = $1";
        match &self.pool {
            Pool::Sqlite(pool) => sqlx::query(sql).bind(token).execute(pool).await.map(|_| ()),
            Pool::Postgres(pool) => sqlx::query(sql).bind(token).execute(pool).await.map(|_| ()),
        }
        .context("revoke browser session")
    }

    pub async fn purge_expired_browser_auth(&self) -> Result<()> {
        let mut tx = self.begin_storage_transaction().await?;
        let now = Utc::now();
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM sessions WHERE expires_at < $1")
                .bind(now.to_rfc3339_opts(SecondsFormat::Nanos, true)),
            execute
        )
        .context("expire browser sessions")?;
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM auth_challenges WHERE expires_at_ms <= $1")
                .bind(now.timestamp_millis()),
            execute
        )
        .context("expire authentication challenges")?;
        storage_query!(
            &mut tx,
            sqlx::query("DELETE FROM saml_login_state WHERE expires_at <= $1")
                .bind(now.timestamp_millis()),
            execute
        )
        .context("expire SAML request and assertion state")?;
        tx.commit()
            .await
            .context("commit browser credential cleanup")
    }
}

pub(crate) async fn finish_primary_login(
    tx: &mut UploadTransaction,
    identity: Identity,
    password_hash: &str,
    info: LoginContext<'_>,
    ldap: Option<LdapTotpBinding>,
) -> Result<PasswordLogin> {
    // A verified administrator may sign in to end maintenance. The normal
    // second factor still applies.
    if !identity.is_admin && !login_during_maintenance(tx, None).await? {
        return Ok(PasswordLogin::Maintenance);
    }
    let method = if ldap.is_some() { "ldap" } else { "password" };
    let totp: bool = storage_query!(
        tx,
        sqlx::query_scalar("SELECT totp_enabled <> 0 FROM users WHERE id = $1").bind(identity.id),
        fetch_one
    )?;
    if totp {
        let challenge = stage_primary_totp(tx, identity.id, password_hash, info, ldap).await?;
        return Ok(PasswordLogin::Totp(challenge));
    }
    let site: bool = storage_query!(
        tx,
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND require_2fa_global <> 0)"
        ),
        fetch_one
    )
    .context("check site login factor policy")?;
    let lock = tx.locking_sql("", " FOR SHARE OF o, m");
    let sql = format!(
        "SELECT o.require_2fa <> 0 FROM org_members m JOIN orgs o ON o.id = m.org_id
        WHERE m.user_id = $1 ORDER BY o.id{lock}"
    );
    let org_policy: Vec<bool> = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(identity.id),
        fetch_all
    )
    .context("check organization login factor policies")?;
    let organization = org_policy.into_iter().any(|required| required);
    if site || organization {
        let reason = if site {
            "site-wide policy"
        } else {
            "org policy"
        };
        let failed = format!("2fa required: {reason}");
        record_login(tx, identity.id, info, method, Some(&failed)).await?;
        return Ok(PasswordLogin::FactorRequired(reason));
    }
    let session = issue_session(tx, identity, info, method, None).await?;
    Ok(PasswordLogin::Session(session))
}

pub(crate) async fn login_during_maintenance(
    tx: &mut UploadTransaction,
    maintenance_admin: Option<i64>,
) -> Result<bool> {
    let sql = format!(
        "SELECT NOT EXISTS (SELECT 1 FROM site_settings WHERE id = 1 AND maintenance <> 0)
             OR EXISTS (SELECT 1 FROM users u WHERE u.id = $1 AND u.is_admin <> 0 AND {ACTIVE_USER})"
    );
    storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql)).bind(maintenance_admin),
        fetch_one
    )
    .context("check account login during maintenance")
}

pub(crate) async fn issue_session(
    tx: &mut UploadTransaction,
    identity: Identity,
    info: LoginContext<'_>,
    method: &str,
    history: Option<LoginContext<'_>>,
) -> Result<BrowserSession> {
    let mut random = [0; 32];
    getrandom::fill(&mut random).map_err(|error| anyhow!("generate session token: {error}"))?;
    let token = hex::encode(random);
    let at = Utc::now();
    let expires_at = at + SESSION_TTL;
    let timestamp = at.to_rfc3339_opts(SecondsFormat::Nanos, true);
    let expires = expires_at.to_rfc3339_opts(SecondsFormat::Nanos, true);
    storage_query!(
        &mut *tx,
        sqlx::query(
            "INSERT INTO sessions (token, user_id, created_at, expires_at, last_seen_at, ip, user_agent)
             VALUES ($1, $2, $3, $4, $3, $5, $6)"
        )
        .bind(&token).bind(identity.id).bind(&timestamp).bind(&expires)
        .bind(info.ip).bind(info.user_agent),
        execute
    ).context("save browser session")?;
    storage_query!(
        &mut *tx,
        sqlx::query("UPDATE users SET last_login_at = $1 WHERE id = $2")
            .bind(&timestamp)
            .bind(identity.id),
        execute
    )
    .context("record account last login")?;
    record_login(tx, identity.id, history.unwrap_or(info), method, None).await?;
    Ok(BrowserSession {
        token,
        expires_at,
        identity,
    })
}

pub(crate) async fn record_login(
    tx: &mut UploadTransaction,
    user_id: i64,
    info: LoginContext<'_>,
    method: &str,
    failure: Option<&str>,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO login_history (user_id, ts, ip, user_agent, method, success, fail_reason)
             VALUES ($1, $2, $3, $4, $5, $6, $7)"
        )
        .bind(user_id)
        .bind(crate::catalog::now())
        .bind(info.ip)
        .bind(info.user_agent)
        .bind(method)
        .bind(i64::from(failure.is_none()))
        .bind(failure.unwrap_or_default()),
        execute
    )
    .context("record browser login history")
}
