mod challenges;
mod saml;

pub use saml::SamlLinkClaim;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::{
    BrowserCredentialProof, CredentialBrowser, LoginContext, OidcLoginState, Pool, SsoKind,
    SsoProviderVersion, Store,
    browser_reauth::lock_credential_browser,
    browser_sessions::login_during_maintenance,
    catalog::now,
    external_accounts::claim_external_subject,
    lfs_write::{UploadTransaction, storage_query},
    sso_providers::lock_sso_provider_version,
};

const IDENTITY_FIELDS: &str = "id, provider, issuer, email, created_at";

#[derive(Serialize, sqlx::FromRow)]
pub struct ExternalIdentity {
    pub id: i64,
    pub provider: String,
    #[serde(skip)]
    pub issuer: String,
    pub email: String,
    created_at: String,
    #[sqlx(default)]
    pub available: bool,
}

pub struct IdentityLoginMethod {
    pub provider: String,
    pub issuer: String,
    pub version: Option<SsoProviderVersion>,
}

#[derive(Deserialize, Serialize)]
pub struct IdentityLinkRequest {
    pub proof: BrowserCredentialProof,
    pub name: String,
    pub issuer: String,
    pub display_name: String,
    pub flow: OidcLoginState,
}

#[derive(Deserialize, Serialize)]
pub struct IdentityLinkApproval {
    proof: BrowserCredentialProof,
    #[serde(default)]
    pub kind: SsoKind,
    pub name: String,
    pub issuer: String,
    pub provider_tag: String,
    pub display_name: String,
    pub email: String,
    subject: String,
}

#[derive(Deserialize, Serialize)]
pub struct SamlIdentityLinkRequest {
    pub proof: BrowserCredentialProof,
    pub name: String,
    pub issuer: String,
    pub display_name: String,
    pub provider_tag: String,
}

impl IdentityLinkRequest {
    pub fn approve(self, subject: String, email: String) -> IdentityLinkApproval {
        IdentityLinkApproval {
            proof: self.proof,
            kind: SsoKind::Oidc,
            name: self.name,
            issuer: self.issuer,
            provider_tag: self.flow.provider_tag,
            display_name: self.display_name,
            subject,
            email,
        }
    }
}

pub enum IdentityLinkError {
    NotFound,
    CredentialsChanged,
    ProviderChanged,
    SubjectInUse,
    LastLoginMethod,
    Maintenance,
    Unavailable(anyhow::Error),
}

impl From<anyhow::Error> for IdentityLinkError {
    fn from(error: anyhow::Error) -> Self {
        Self::Unavailable(error)
    }
}

impl Store {
    pub async fn list_external_identities(&self, user_id: i64) -> Result<Vec<ExternalIdentity>> {
        let sql = format!(
            "SELECT {IDENTITY_FIELDS} FROM identities WHERE user_id = $1 AND revoked_at = ''
            AND (provider LIKE 'oidc:%' OR provider LIKE 'saml:%') ORDER BY id"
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
        .context("read external identities")
    }

    pub async fn confirm_identity_link(
        &self,
        session: &str,
        token: &str,
        approval: &IdentityLinkApproval,
        provider: &IdentityLoginMethod,
        context: LoginContext<'_>,
    ) -> Result<ExternalIdentity, IdentityLinkError> {
        if provider.provider != approval.kind.provider(&approval.name)
            || provider.issuer != approval.issuer
        {
            return Err(IdentityLinkError::ProviderChanged);
        }
        let mut tx = self.begin_site_write_transaction().await?;
        require_provider(&mut tx, provider.version.as_ref()).await?;
        let browser = mutation_browser(&mut tx, session, &approval.proof).await?;
        // The confirmed approval and identity write commit together. A
        // transient store failure does not consume the user's approval.
        let claimed =
            challenges::claim_approval(&mut tx, session, token, browser.identity.id).await?;
        if claimed.as_ref().is_none_or(|current| {
            current.provider_tag != approval.provider_tag
                || current.kind != approval.kind
                || current.issuer != approval.issuer
                || current.name != approval.name
                || current.subject != approval.subject
        }) {
            return Err(IdentityLinkError::NotFound);
        }

        if !claim_external_subject(
            &mut tx,
            approval.kind.as_str(),
            &approval.issuer,
            &approval.subject,
            browser.identity.id,
        )
        .await?
        {
            return Err(IdentityLinkError::SubjectInUse);
        }
        let sql = format!("INSERT INTO identities (user_id, provider, sub, issuer, email, created_at)
            VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT(provider, sub) DO UPDATE SET
              issuer = excluded.issuer, email = excluded.email, revoked_at = ''
              WHERE identities.user_id = excluded.user_id AND (identities.issuer = '' OR identities.issuer = excluded.issuer)
            RETURNING {IDENTITY_FIELDS}");
        let identity: Option<ExternalIdentity> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(browser.identity.id)
                .bind(&provider.provider)
                .bind(&approval.subject)
                .bind(&approval.issuer)
                .bind(&approval.email)
                .bind(now()),
            fetch_optional
        )
        .context("link external identity")?;
        let mut identity = identity.ok_or(IdentityLinkError::SubjectInUse)?;
        audit_identity_change(
            &mut tx,
            &browser,
            "auth.identity.link",
            identity.id,
            &identity.provider,
            context,
        )
        .await?;
        tx.commit().await.context("commit external identity link")?;
        identity.available = true;
        Ok(identity)
    }

    pub async fn unlink_external_identity(
        &self,
        session: &str,
        proof: &BrowserCredentialProof,
        id: i64,
        mut methods: Vec<IdentityLoginMethod>,
        context: LoginContext<'_>,
    ) -> Result<(), IdentityLinkError> {
        let mut tx = self.begin_site_write_transaction().await?;
        methods.sort_unstable_by_key(|method| method.version.as_ref().map(|version| version.id));
        let mut available = Vec::with_capacity(methods.len());
        for method in methods {
            if let Some(version) = &method.version
                && !lock_sso_provider_version(&mut tx, version).await?
            {
                continue;
            }
            available.push(method);
        }
        let browser = mutation_browser(&mut tx, session, proof).await?;
        let provider: Option<String> = storage_query!(&mut tx, sqlx::query_scalar("UPDATE identities SET revoked_at = $3
            WHERE id = $1 AND user_id = $2 AND revoked_at = '' AND (provider LIKE 'oidc:%' OR provider LIKE 'saml:%')
            RETURNING provider").bind(id).bind(browser.identity.id).bind(now()), fetch_optional)
            .context("revoke external identity")?;
        let provider = provider.ok_or(IdentityLinkError::NotFound)?;

        let (sso_required, totp_required) = account_policies(&mut tx, browser.identity.id).await?;
        let local_usable =
            proof.verified_password && !sso_required && (browser.totp_enabled || !totp_required);
        if !local_usable
            && !usable_external_method(&mut tx, &browser, &available, totp_required).await?
        {
            return Err(IdentityLinkError::LastLoginMethod);
        }
        for sql in [
            "DELETE FROM sessions WHERE user_id = $1",
            "DELETE FROM auth_challenges WHERE user_id = $1",
        ] {
            storage_query!(&mut tx, sqlx::query(sql).bind(browser.identity.id), execute)
                .context("revoke browser credentials after unlinking external identity")?;
        }
        audit_identity_change(
            &mut tx,
            &browser,
            "auth.identity.unlink",
            id,
            &provider,
            context,
        )
        .await?;
        tx.commit()
            .await
            .context("commit external identity removal")?;
        Ok(())
    }
}

async fn account_policies(tx: &mut UploadTransaction, user_id: i64) -> Result<(bool, bool)> {
    let lock = tx.locking_sql("", " FOR SHARE OF o, m");
    let sql = format!(
        "SELECT o.require_sso <> 0, o.require_2fa <> 0 FROM org_members m
        JOIN orgs o ON o.id = m.org_id WHERE m.user_id = $1 ORDER BY o.id{lock}"
    );
    let orgs: Vec<(bool, bool)> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(user_id),
        fetch_all
    )
    .context("read external identity login policies")?;
    let site_requires_totp: bool = storage_query!(
        tx,
        sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM site_settings WHERE id = 1 AND require_2fa_global <> 0)"
        ),
        fetch_one
    )
    .context("read global factor policy")?;
    Ok((
        orgs.iter().any(|(sso, _)| *sso),
        site_requires_totp || orgs.iter().any(|(_, totp)| *totp),
    ))
}

async fn usable_external_method(
    tx: &mut UploadTransaction,
    browser: &CredentialBrowser,
    methods: &[IdentityLoginMethod],
    totp_required: bool,
) -> Result<bool> {
    for method in methods {
        if method.provider == "ldap" && totp_required && !browser.totp_enabled {
            continue;
        }
        let lock = tx.locking_sql("", " FOR SHARE");
        let sql = format!(
            "SELECT id FROM identities WHERE user_id = $1 AND provider = $2 AND revoked_at = ''
            AND (issuer = $3 OR (provider = 'ldap' AND issuer = '')) ORDER BY id LIMIT 1{lock}"
        );
        let valid: Option<i64> = storage_query!(
            tx,
            sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
                .bind(browser.identity.id)
                .bind(&method.provider)
                .bind(&method.issuer),
            fetch_optional
        )
        .context("recheck alternate external login")?;
        if valid.is_some() {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn require_provider(
    tx: &mut UploadTransaction,
    version: Option<&SsoProviderVersion>,
) -> Result<(), IdentityLinkError> {
    if let Some(version) = version
        && !lock_sso_provider_version(tx, version).await?
    {
        return Err(IdentityLinkError::ProviderChanged);
    }
    Ok(())
}

async fn mutation_browser(
    tx: &mut UploadTransaction,
    session: &str,
    proof: &BrowserCredentialProof,
) -> Result<CredentialBrowser, IdentityLinkError> {
    let browser = lock_credential_browser(tx, session, proof)
        .await?
        .ok_or(IdentityLinkError::CredentialsChanged)?;
    if !browser.identity.is_admin && !login_during_maintenance(tx, None).await? {
        return Err(IdentityLinkError::Maintenance);
    }
    Ok(browser)
}

async fn audit_identity_change(
    tx: &mut UploadTransaction,
    browser: &CredentialBrowser,
    action: &str,
    identity_id: i64,
    provider: &str,
    context: LoginContext<'_>,
) -> Result<()> {
    let user = &browser.identity;
    let detail = json!({ "identity_id": identity_id, "provider": provider }).to_string();
    storage_query!(tx, sqlx::query("INSERT INTO audit_events
        (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
        VALUES ($1, $2, $3, $4, 'user', $2, $3, $5, $6, $7)")
        .bind(now()).bind(user.id).bind(&user.username).bind(action).bind(context.ip).bind(context.user_agent)
        .bind(detail), execute).context("record external identity audit event")?;
    Ok(())
}
