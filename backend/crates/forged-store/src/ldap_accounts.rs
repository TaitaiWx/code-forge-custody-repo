use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::{
    Identity, LoginContext, PasswordLogin, Store,
    authentication::ACTIVE_USER,
    browser_sessions::{finish_primary_login, login_during_maintenance},
    catalog::{SETUP_OCCUPIED, now},
    external_accounts::{available_username, claim_external_subject},
    lfs_write::{UploadTransaction, storage_query},
};

pub struct LdapIdentityClaim<'a> {
    pub issuer: &'a str,
    pub dn: &'a str,
    pub username: &'a str,
    pub new_account_email: Option<&'a str>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct LdapTotpBinding {
    pub identity_id: i64,
    pub issuer: String,
}

#[derive(sqlx::FromRow)]
struct BoundAccount {
    #[sqlx(flatten)]
    user: Identity,
    password_hash: String,
    identity_id: i64,
    issuer: String,
    active: bool,
}

impl Store {
    pub async fn begin_ldap_login(
        &self,
        claim: LdapIdentityClaim<'_>,
        request: LoginContext<'_>,
    ) -> Result<PasswordLogin> {
        if claim.issuer.is_empty() || claim.dn.is_empty() {
            return Ok(PasswordLogin::Invalid);
        }
        let mut tx = self.begin_storage_transaction().await?;
        let account = ldap_account(&mut tx, claim.dn).await?;
        if let Some(account) = account.filter(|account| !account.issuer.is_empty()) {
            return complete_login(tx, account, claim.issuer, request).await;
        }

        // Only provisioning and migration of legacy links need the exclusive
        // site lock. Re-read after acquiring it to resolve races with Go and Rust.
        drop(tx);
        let mut tx = self.begin_site_write_transaction().await?;
        let account = match ldap_account(&mut tx, claim.dn).await? {
            Some(mut account) => {
                if !account.active {
                    return Ok(PasswordLogin::Invalid);
                }
                if account.issuer.is_empty() {
                    if !account.user.is_admin && !login_during_maintenance(&mut tx, None).await? {
                        return Ok(PasswordLogin::Maintenance);
                    }
                    if !claim_external_subject(
                        &mut tx,
                        "ldap",
                        claim.issuer,
                        claim.dn,
                        account.user.id,
                    )
                    .await?
                    {
                        return Ok(PasswordLogin::Invalid);
                    }
                    storage_query!(
                        &mut tx,
                        sqlx::query(
                            "UPDATE identities SET issuer = $2
                        WHERE id = $1 AND provider = 'ldap' AND issuer = '' AND revoked_at = ''"
                        )
                        .bind(account.identity_id)
                        .bind(claim.issuer),
                        execute
                    )
                    .context("pin legacy LDAP link")?;
                    account.issuer = claim.issuer.to_owned();
                }
                account
            }
            None => {
                if !login_during_maintenance(&mut tx, None).await? {
                    return Ok(PasswordLogin::Maintenance);
                }
                let Some(account) = provision_ldap_account(&mut tx, &claim).await? else {
                    return Ok(PasswordLogin::Invalid);
                };
                account
            }
        };
        complete_login(tx, account, claim.issuer, request).await
    }
}

async fn complete_login(
    mut tx: UploadTransaction,
    account: BoundAccount,
    issuer: &str,
    request: LoginContext<'_>,
) -> Result<PasswordLogin> {
    if !account.active || account.issuer != issuer {
        return Ok(PasswordLogin::Invalid);
    }
    let binding = LdapTotpBinding {
        identity_id: account.identity_id,
        issuer: account.issuer,
    };
    if !ldap_binding_active(&mut tx, account.user.id, &binding).await? {
        return Ok(PasswordLogin::Invalid);
    }
    let result = finish_primary_login(
        &mut tx,
        account.user,
        &account.password_hash,
        request,
        Some(binding),
    )
    .await?;
    if !matches!(result, PasswordLogin::Maintenance | PasswordLogin::Invalid) {
        tx.commit().await.context("commit LDAP login")?;
    }
    Ok(result)
}

async fn ldap_account(tx: &mut UploadTransaction, dn: &str) -> Result<Option<BoundAccount>> {
    let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
    let sql = format!(
        "SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
               u.is_admin <> 0 AS is_admin, u.email_verified_at, u.password_hash,
               i.id AS identity_id, i.issuer, ({ACTIVE_USER} AND i.revoked_at = '') AS active
        FROM identities i JOIN users u ON u.id = i.user_id
        WHERE i.provider = 'ldap' AND i.sub = $1{lock}"
    );
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(dn),
        fetch_optional
    )
    .context("read bound LDAP account")
}

pub(crate) async fn ldap_binding_active(
    tx: &mut UploadTransaction,
    user_id: i64,
    binding: &LdapTotpBinding,
) -> Result<bool> {
    let lock = tx.locking_sql("", " FOR SHARE");
    let sql = format!(
        "SELECT id FROM identities WHERE id = $1 AND user_id = $2
        AND issuer = $3 AND provider = 'ldap' AND revoked_at = ''{lock}"
    );
    let id: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(binding.identity_id)
            .bind(user_id)
            .bind(&binding.issuer),
        fetch_optional
    )
    .context("verify LDAP binding")?;
    Ok(id.is_some())
}

async fn provision_ldap_account(
    tx: &mut UploadTransaction,
    claim: &LdapIdentityClaim<'_>,
) -> Result<Option<BoundAccount>> {
    let Some(email) = claim.new_account_email else {
        return Ok(None);
    };
    // The first account belongs to the installer. An LDAP user must not
    // occupy the database before that administrator has been created.
    let setup_complete: bool = storage_query!(tx, sqlx::query_scalar(SETUP_OCCUPIED), fetch_one)?;
    if !setup_complete {
        return Ok(None);
    }
    let collation = tx.locking_sql("$1", "CAST($1 AS citext)");
    let taken = format!("SELECT EXISTS (SELECT 1 FROM users WHERE email = {collation})");
    let email_taken: bool = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(taken)).bind(email),
        fetch_one
    )?;
    let owner = "SELECT user_id FROM sso_subject_owners WHERE kind = 'ldap' AND issuer = $1 AND subject = $2";
    let previous_owner: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(owner).bind(claim.issuer).bind(claim.dn),
        fetch_optional
    )?;
    if email_taken || previous_owner.is_some() {
        return Ok(None);
    }

    let username = available_username(tx, claim.username, email).await?;
    let created = now();
    let id: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(
            "INSERT INTO users
        (username, email, password_hash, is_admin, auth_source, created_at, updated_at)
        VALUES ($1, $2, '', 0, 'ldap', $3, $3) ON CONFLICT DO NOTHING RETURNING id"
        )
        .bind(&username)
        .bind(email)
        .bind(&created),
        fetch_optional
    )
    .context("provision LDAP user")?;
    let Some(id) = id else {
        return Ok(None);
    };
    if !claim_external_subject(tx, "ldap", claim.issuer, claim.dn, id).await? {
        return Ok(None);
    }
    let identity_id: i64 = storage_query!(
        tx,
        sqlx::query_scalar(
            "INSERT INTO identities
        (user_id, provider, issuer, sub, email, created_at)
        VALUES ($1, 'ldap', $2, $3, $4, $5) RETURNING id"
        )
        .bind(id)
        .bind(claim.issuer)
        .bind(claim.dn)
        .bind(email)
        .bind(&created),
        fetch_one
    )
    .context("bind provisioned LDAP user")?;
    Ok(Some(BoundAccount {
        user: Identity {
            id,
            username,
            email: email.to_owned(),
            is_admin: false,
            email_verified_at: None,
        },
        password_hash: String::new(),
        identity_id,
        issuer: claim.issuer.to_owned(),
        active: true,
    }))
}
