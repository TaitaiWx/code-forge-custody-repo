use anyhow::{Context, Result};

use crate::{
    BrowserSession, Identity, LoginContext, Store,
    authentication::ACTIVE_USER,
    browser_sessions::{issue_session, login_during_maintenance, record_login},
    browser_totp::stage_passkey_totp,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
};

use super::{PasskeyError, StoredPasskey};

pub enum PasskeyLogin {
    Session(BrowserSession),
    Totp(String),
    SsoRequired,
    FactorRequired(&'static str),
}

pub struct VerifiedPasskeyUse<'a> {
    pub original: &'a StoredPasskey,
    pub updated_credential: &'a str,
    pub handle: &'a str,
    pub browser: &'a str,
}

#[derive(sqlx::FromRow)]
struct PasskeyUser {
    #[sqlx(flatten)]
    identity: Identity,
    password_hash: String,
    totp_enabled: bool,
}

impl Store {
    pub async fn finish_passkey_login(
        &self,
        proof: VerifiedPasskeyUse<'_>,
        request: LoginContext<'_>,
    ) -> Result<PasskeyLogin, PasskeyError> {
        let key = proof.original;
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin passkey login")?;
        let user = lock_user(&mut tx, key.user_id)
            .await?
            .ok_or(PasskeyError::InvalidProof)?;
        if !user.identity.is_admin && !login_during_maintenance(&mut tx, None).await? {
            return Err(PasskeyError::Maintenance);
        }
        let policy = passkey_policy(&mut tx, user.identity.id).await?;
        if policy.sso_required {
            return Ok(PasskeyLogin::SsoRequired);
        }
        let updated: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "UPDATE user_passkeys
            SET credential = $6, last_used_at = $7, revision = revision + 1
            WHERE id = $1 AND user_id = $2 AND rp_id = $3 AND credential_id = $4 AND revision = $5
            AND EXISTS (SELECT 1 FROM passkey_user_handles WHERE user_id = $2 AND handle = $8)
            RETURNING id"
            )
            .bind(key.id)
            .bind(user.identity.id)
            .bind(&key.rp_id)
            .bind(&key.credential_id)
            .bind(key.revision)
            .bind(proof.updated_credential)
            .bind(now())
            .bind(proof.handle),
            fetch_optional
        )
        .context("advance passkey revision")?;
        if updated.is_none() {
            return Err(PasskeyError::InvalidProof);
        }
        let result = if user.totp_enabled {
            PasskeyLogin::Totp(
                stage_passkey_totp(
                    &mut tx,
                    user.identity.id,
                    &user.password_hash,
                    request,
                    key.id,
                    proof.browser,
                )
                .await?,
            )
        } else if let Some(reason) = policy.factor_requirement {
            let failure = format!("2fa required: {reason}");
            record_login(
                &mut tx,
                user.identity.id,
                request,
                "passkey",
                Some(&failure),
            )
            .await?;
            PasskeyLogin::FactorRequired(reason)
        } else {
            PasskeyLogin::Session(
                issue_session(&mut tx, user.identity, request, "passkey", None).await?,
            )
        };
        tx.commit().await.context("commit passkey login")?;
        Ok(result)
    }
}

async fn lock_user(tx: &mut UploadTransaction, id: i64) -> Result<Option<PasskeyUser>> {
    let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
    let sql = format!("SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
        u.is_admin <> 0 AS is_admin, u.email_verified_at, u.password_hash, u.totp_enabled <> 0 AS totp_enabled
        FROM users u WHERE u.id = $1 AND {ACTIVE_USER}{lock}");
    storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(id),
        fetch_optional
    )
    .context("lock passkey user")
}

pub(crate) async fn passkey_can_finish_totp(
    tx: &mut UploadTransaction,
    user_id: i64,
    id: i64,
    rp_id: &str,
) -> Result<bool> {
    let lock = tx.locking_sql("", " FOR SHARE");
    let sql =
        format!("SELECT id FROM user_passkeys WHERE id = $1 AND user_id = $2 AND rp_id = $3{lock}");
    let key: Option<i64> = storage_query!(
        tx,
        sqlx::query_scalar(sqlx::AssertSqlSafe(sql))
            .bind(id)
            .bind(user_id)
            .bind(rp_id),
        fetch_optional
    )
    .context("revalidate passkey in two-factor login")?;
    Ok(key.is_some() && !passkey_policy(tx, user_id).await?.sso_required)
}

struct PasskeyPolicy {
    sso_required: bool,
    factor_requirement: Option<&'static str>,
}

async fn passkey_policy(tx: &mut UploadTransaction, user_id: i64) -> Result<PasskeyPolicy> {
    let lock = tx.locking_sql("", " FOR SHARE OF o, m");
    let sql = format!("SELECT o.require_sso <> 0, o.require_2fa <> 0 FROM org_members m JOIN orgs o ON o.id = m.org_id
        WHERE m.user_id = $1 ORDER BY o.id{lock}");
    let orgs: Vec<(bool, bool)> = storage_query!(
        tx,
        sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(user_id),
        fetch_all
    )
    .context("read organization passkey policies")?;
    let site: bool = storage_query!(
        tx,
        sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM site_settings WHERE id = 1
        AND require_2fa_global <> 0)"
        ),
        fetch_one
    )
    .context("read site passkey factor policy")?;
    let organization_totp = orgs.iter().any(|(_, totp)| *totp);
    let factor_requirement = if site {
        Some("site-wide policy")
    } else if organization_totp {
        Some("org policy")
    } else {
        None
    };
    Ok(PasskeyPolicy {
        sso_required: orgs.iter().any(|(sso, _)| *sso),
        factor_requirement,
    })
}
