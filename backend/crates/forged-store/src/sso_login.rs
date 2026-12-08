use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    BrowserSession, Identity, LoginContext, SsoProviderVersion, Store,
    authentication::ACTIVE_USER,
    browser_sessions::{issue_session, login_during_maintenance},
    catalog::{SETUP_OCCUPIED, now},
    external_accounts::{available_username, claim_external_subject},
    lfs_write::{UploadTransaction, storage_query},
    sso_providers::lock_sso_provider_version,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SsoKind {
    #[default]
    Oidc,
    Saml,
}

impl SsoKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oidc => "oidc",
            Self::Saml => "saml",
        }
    }

    pub fn provider(self, name: &str) -> String {
        format!("{}:{name}", self.as_str())
    }
}

pub struct SsoIdentityClaim<'a> {
    pub kind: SsoKind,
    pub name: &'a str,
    pub issuer: &'a str,
    pub subject: &'a str,
    pub username: &'a str,
    pub new_account_email: Option<&'a str>,
    pub version: Option<&'a SsoProviderVersion>,
}

pub enum SsoLoginError {
    IdentityUnavailable,
    ProviderChanged,
    EmailInUse,
    Maintenance,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for SsoLoginError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

#[derive(sqlx::FromRow)]
struct BoundAccount {
    #[sqlx(flatten)]
    user: Identity,
    identity_id: i64,
    issuer: String,
    active: bool,
}

impl Store {
    pub async fn complete_sso_login(
        &self,
        claim: SsoIdentityClaim<'_>,
        info: LoginContext<'_>,
    ) -> Result<BrowserSession, SsoLoginError> {
        let provider = claim.kind.provider(claim.name);
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin SSO session")?;
        check_provider(&mut tx, claim.version).await?;
        let current = bound_account(&mut tx, &provider, claim.subject).await?;
        if let Some(account) = current.filter(|account| !account.issuer.is_empty()) {
            verify_bound_account(&mut tx, &account, claim.issuer).await?;
            return finish(tx, account.user, claim.kind, info).await;
        }

        // Provisioning and pinning unbound links serialize against concurrent
        // account changes. No network request is made with this lock held.
        drop(tx);
        let mut tx = self.begin_site_write_transaction().await?;
        check_provider(&mut tx, claim.version).await?;
        let user = match bound_account(&mut tx, &provider, claim.subject).await? {
            Some(account) => {
                let user_id = account.user.id;
                if account.issuer.is_empty() && account.active {
                    if !claim_external_subject(
                        &mut tx,
                        claim.kind.as_str(),
                        claim.issuer,
                        claim.subject,
                        user_id,
                    )
                    .await?
                    {
                        return Err(SsoLoginError::IdentityUnavailable);
                    }
                    let updated: Option<i64> = storage_query!(
                        &mut tx,
                        sqlx::query_scalar(
                            "UPDATE identities SET issuer = $2
                        WHERE id = $1 AND issuer = '' AND revoked_at = '' RETURNING id"
                        )
                        .bind(account.identity_id)
                        .bind(claim.issuer),
                        fetch_optional
                    )
                    .context("pin legacy SSO issuer")?;
                    if updated.is_none() {
                        return Err(SsoLoginError::IdentityUnavailable);
                    }
                } else {
                    verify_bound_account(&mut tx, &account, claim.issuer).await?;
                }
                account.user
            }
            None => new_account(&mut tx, &provider, &claim).await?,
        };
        finish(tx, user, claim.kind, info).await
    }
}

async fn check_provider(
    tx: &mut UploadTransaction,
    version: Option<&SsoProviderVersion>,
) -> Result<(), SsoLoginError> {
    if let Some(version) = version
        && !lock_sso_provider_version(tx, version).await?
    {
        return Err(SsoLoginError::ProviderChanged);
    }
    Ok(())
}

async fn finish(
    mut tx: UploadTransaction,
    user: Identity,
    kind: SsoKind,
    info: LoginContext<'_>,
) -> Result<BrowserSession, SsoLoginError> {
    if !user.is_admin && !login_during_maintenance(&mut tx, None).await? {
        return Err(SsoLoginError::Maintenance);
    }
    let session = issue_session(&mut tx, user, info, kind.as_str(), None).await?;
    tx.commit().await.context("commit SSO login")?;
    Ok(session)
}

async fn bound_account(
    tx: &mut UploadTransaction,
    provider: &str,
    subject: &str,
) -> Result<Option<BoundAccount>> {
    let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
    let sql = format!("SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
        u.is_admin <> 0 AS is_admin, u.email_verified_at, i.id AS identity_id, i.issuer,
        ({ACTIVE_USER} AND i.revoked_at = '') AS active
        FROM identities i JOIN users u ON u.id = i.user_id WHERE i.provider = $1 AND i.sub = $2{lock}");
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql))
            .bind(provider)
            .bind(subject),
        fetch_optional
    )
    .context("look up SSO subject")
}

async fn verify_bound_account(
    tx: &mut UploadTransaction,
    account: &BoundAccount,
    issuer: &str,
) -> Result<(), SsoLoginError> {
    if !account.active || account.issuer != issuer {
        return Err(SsoLoginError::IdentityUnavailable);
    }
    let lock = tx.locking_sql("", " FOR SHARE");
    let sql = format!(
        "SELECT id FROM identities WHERE id = $1 AND user_id = $2 AND issuer = $3 AND revoked_at = ''{lock}"
    );
    let active: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(account.identity_id)
            .bind(account.user.id)
            .bind(issuer),
        fetch_optional
    )
    .context("recheck SSO binding")?;
    if active.is_none() {
        return Err(SsoLoginError::IdentityUnavailable);
    }
    Ok(())
}

async fn new_account(
    tx: &mut UploadTransaction,
    provider: &str,
    claim: &SsoIdentityClaim<'_>,
) -> Result<Identity, SsoLoginError> {
    if !login_during_maintenance(tx, None).await? {
        return Err(SsoLoginError::Maintenance);
    }
    let Some(email) = claim.new_account_email else {
        return Err(SsoLoginError::IdentityUnavailable);
    };
    let setup: bool = storage_query!(tx, sqlx::query_scalar(SETUP_OCCUPIED), fetch_one)
        .context("check first-run setup")?;
    if !setup {
        return Err(SsoLoginError::IdentityUnavailable);
    }
    let collation = tx.locking_sql("$1", "CAST($1 AS citext)");
    let email_sql = format!("SELECT EXISTS(SELECT 1 FROM users WHERE email = {collation})");
    let email_taken: bool = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(email_sql)).bind(email),
        fetch_one
    )
    .context("check availability of SSO account email")?;
    if email_taken {
        return Err(SsoLoginError::EmailInUse);
    }
    let previous_owner: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(
            "SELECT user_id FROM sso_subject_owners
        WHERE kind = $3 AND issuer = $1 AND subject = $2"
        )
        .bind(claim.issuer)
        .bind(claim.subject)
        .bind(claim.kind.as_str()),
        fetch_optional
    )
    .context("check SSO subject ownership")?;
    if previous_owner.is_some() {
        return Err(SsoLoginError::IdentityUnavailable);
    }

    let username = available_username(tx, claim.username, email).await?;
    let timestamp = now();
    let id: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(
            "INSERT INTO users
        (username, email, password_hash, is_admin, auth_source, created_at, updated_at)
        VALUES ($1, $2, '', 0, $3, $4, $4) ON CONFLICT DO NOTHING RETURNING id"
        )
        .bind(&username)
        .bind(email)
        .bind(provider)
        .bind(&timestamp),
        fetch_optional
    )
    .context("provision SSO account")?;
    let id = id.ok_or(SsoLoginError::EmailInUse)?;
    if !claim_external_subject(tx, claim.kind.as_str(), claim.issuer, claim.subject, id).await? {
        return Err(SsoLoginError::IdentityUnavailable);
    }
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO identities (user_id, provider, issuer, sub, email, created_at)
        VALUES ($1, $2, $3, $4, $5, $6)"
        )
        .bind(id)
        .bind(provider)
        .bind(claim.issuer)
        .bind(claim.subject)
        .bind(email)
        .bind(&timestamp),
        execute
    )
    .context("bind provisioned SSO account")?;
    Ok(Identity {
        id,
        username,
        email: email.to_owned(),
        is_admin: false,
        email_verified_at: None,
    })
}
