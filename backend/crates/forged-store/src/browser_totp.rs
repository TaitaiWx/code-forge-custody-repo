use anyhow::{Context, Result, anyhow};
use data_encoding::BASE32_NOPAD;
use hmac::{Hmac, Mac, digest::CtOutput};
use jiff::{SignedDuration, Timestamp};
use serde::{Deserialize, Serialize};
use sha1::Sha1;
use sha2::{Digest, Sha256};

use crate::{
    Store,
    authentication::{ACTIVE_USER, Identity},
    browser_sessions::{BrowserSession, LoginContext, issue_session, login_during_maintenance},
    ldap_accounts::{LdapTotpBinding, ldap_binding_active},
    lfs_write::{UploadTransaction, storage_query},
    passkeys::passkey_can_finish_totp,
};

const TOTP_LOGIN_KIND: &str = "totp-login";
const LDAP_TOTP_LOGIN_KIND: &str = "ldap-totp-login";
const TTL: SignedDuration = SignedDuration::from_mins(5);

pub enum BrowserTotp {
    Session(BrowserSession),
    Retry(String),
    Invalid,
    Maintenance,
}

pub struct PasskeyTotpContext<'a> {
    pub rp_id: &'a str,
    pub browser: &'a str,
}

// Pending TOTP session payload serialized with PascalCase keys and an RFC 3339 expiry.
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
struct PendingTotp {
    #[serde(rename = "UserID")]
    user_id: i64,
    #[serde(rename = "IP")]
    ip: String,
    user_agent: String,
    password_digest: String,
    expires: Timestamp,
    browser_binding: String,
    #[serde(rename = "PasskeyID")]
    passkey_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ldap_identity: Option<LdapTotpBinding>,
}

#[derive(sqlx::FromRow)]
struct Challenge {
    kind: String,
    binding: String,
    user_id: Option<i64>,
    payload: String,
    expires_at_ms: i64,
}

#[derive(sqlx::FromRow)]
struct TotpUser {
    #[sqlx(flatten)]
    identity: Identity,
    password_hash: String,
    totp_secret: String,
    totp_enabled: bool,
}

pub(crate) async fn stage_primary_totp(
    tx: &mut UploadTransaction,
    user_id: i64,
    password_hash: &str,
    info: LoginContext<'_>,
    ldap_identity: Option<LdapTotpBinding>,
) -> Result<String> {
    save_challenge(
        tx,
        &PendingTotp {
            user_id,
            ip: info.ip.to_owned(),
            user_agent: info.user_agent.to_owned(),
            password_digest: sha256_hex(password_hash),
            expires: Timestamp::now() + TTL,
            browser_binding: String::new(),
            passkey_id: 0,
            ldap_identity,
        },
    )
    .await
}

pub(crate) async fn stage_passkey_totp(
    tx: &mut UploadTransaction,
    user_id: i64,
    password_hash: &str,
    info: LoginContext<'_>,
    passkey_id: i64,
    browser: &str,
) -> Result<String> {
    save_challenge(
        tx,
        &PendingTotp {
            user_id,
            ip: info.ip.to_owned(),
            user_agent: info.user_agent.to_owned(),
            password_digest: sha256_hex(password_hash),
            expires: Timestamp::now() + TTL,
            browser_binding: browser.to_owned(),
            passkey_id,
            ldap_identity: None,
        },
    )
    .await
}

impl Store {
    pub async fn complete_password_totp(
        &self,
        token: &str,
        code: &str,
        history: LoginContext<'_>,
        ldap_issuer: Option<&str>,
        passkey: Option<PasskeyTotpContext<'_>>,
    ) -> Result<BrowserTotp> {
        if token.is_empty() {
            return Ok(BrowserTotp::Invalid);
        }
        let hash = sha256_hex(token);
        let mut tx = self.begin_storage_transaction().await?;
        let challenge: Option<Challenge> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "SELECT kind, binding, user_id, payload, expires_at_ms FROM auth_challenges
                 WHERE token_hash = $1 AND kind IN ('totp-login', 'ldap-totp-login') AND expires_at_ms > $2"
            )
            .bind(&hash)
            .bind(Timestamp::now().as_millisecond()),
            fetch_optional
        )
        .context("read TOTP challenge")?;
        let Some(challenge) = challenge else {
            return Ok(BrowserTotp::Invalid);
        };
        let Ok(pending) = serde_json::from_str::<PendingTotp>(&challenge.payload) else {
            return Ok(BrowserTotp::Invalid);
        };
        if pending.user_id <= 0
            || challenge.user_id != Some(pending.user_id)
            || challenge.expires_at_ms != pending.expires.as_millisecond()
            || challenge.kind != challenge_kind(&pending)
        {
            return Ok(BrowserTotp::Invalid);
        }
        let passkey_rp = if pending.passkey_id > 0 {
            let Some(passkey) = passkey else {
                return Ok(BrowserTotp::Invalid);
            };
            if pending.ldap_identity.is_some()
                || pending.browser_binding.is_empty()
                || challenge.binding != pending.browser_binding
                || pending.browser_binding != passkey.browser
            {
                return Ok(BrowserTotp::Invalid);
            }
            Some(passkey.rp_id)
        } else if pending.passkey_id == 0
            && pending.browser_binding.is_empty()
            && challenge.binding == hash
        {
            None
        } else {
            return Ok(BrowserTotp::Invalid);
        };

        // Lock the account before claiming the challenge, in the same order as revocation.
        let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
        let sql = format!(
            "SELECT u.id, CAST(u.username AS TEXT) AS username, CAST(u.email AS TEXT) AS email,
                    u.is_admin <> 0 AS is_admin, u.email_verified_at,
                    u.password_hash, u.totp_secret, u.totp_enabled <> 0 AS totp_enabled
             FROM users u
             WHERE u.id = $1 AND {ACTIVE_USER}{lock}"
        );
        let user: Option<TotpUser> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(pending.user_id),
            fetch_optional
        )
        .context("lock account for TOTP login")?;
        if !user.as_ref().is_some_and(|user| user.identity.is_admin)
            && !login_during_maintenance(&mut tx, None).await?
        {
            return Ok(BrowserTotp::Maintenance);
        }
        if let Some(binding) = &pending.ldap_identity
            && (user.is_none()
                || ldap_issuer != Some(binding.issuer.as_str())
                || !ldap_binding_active(&mut tx, pending.user_id, binding).await?)
        {
            return Ok(BrowserTotp::Invalid);
        }
        if let Some(rp_id) = passkey_rp
            && (user.is_none()
                || !passkey_can_finish_totp(&mut tx, pending.user_id, pending.passkey_id, rp_id)
                    .await?)
        {
            return Ok(BrowserTotp::Invalid);
        }
        let claimed: Option<String> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "DELETE FROM auth_challenges
                 WHERE token_hash = $1 AND binding = $2 AND kind = $3 AND user_id = $4
                   AND payload = $5 AND expires_at_ms = $6 AND expires_at_ms > $7
                 RETURNING token_hash"
            )
            .bind(&hash)
            .bind(&challenge.binding)
            .bind(&challenge.kind)
            .bind(pending.user_id)
            .bind(&challenge.payload)
            .bind(challenge.expires_at_ms)
            .bind(Timestamp::now().as_millisecond()),
            fetch_optional
        )
        .context("claim TOTP challenge")?;
        let now = Timestamp::now();
        if claimed.is_none() || now.as_millisecond() >= challenge.expires_at_ms {
            return Ok(BrowserTotp::Invalid);
        }

        let outcome = match user.filter(|user| {
            user.totp_enabled
                && !user.totp_secret.is_empty()
                && sha256_hex(&user.password_hash) == pending.password_digest
        }) {
            Some(user) => {
                if verify_code(&user.totp_secret, code, now.as_second())
                    || consume_recovery_code(&mut tx, user.identity.id, code).await?
                {
                    BrowserTotp::Session(
                        issue_session(
                            &mut tx,
                            user.identity,
                            LoginContext {
                                ip: &pending.ip,
                                user_agent: &pending.user_agent,
                            },
                            if passkey_rp.is_some() {
                                "passkey_totp"
                            } else if pending.ldap_identity.is_some() {
                                "ldap_totp"
                            } else {
                                "totp"
                            },
                            Some(history),
                        )
                        .await?,
                    )
                } else {
                    BrowserTotp::Retry(save_challenge(&mut tx, &pending).await?)
                }
            }
            None => BrowserTotp::Invalid,
        };
        tx.commit().await.context("commit TOTP login")?;
        Ok(outcome)
    }
}

async fn save_challenge(tx: &mut UploadTransaction, pending: &PendingTotp) -> Result<String> {
    let mut random = [0; 16];
    getrandom::fill(&mut random).map_err(|error| anyhow!("generate TOTP challenge: {error}"))?;
    let token = BASE32_NOPAD.encode(&random);
    let hash = sha256_hex(&token);
    let binding = if pending.browser_binding.is_empty() {
        &hash
    } else {
        &pending.browser_binding
    };
    let payload = serde_json::to_string(pending)?;
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO auth_challenges(token_hash, kind, binding, user_id, payload, expires_at_ms)
             VALUES ($1, $2, $3, $4, $5, $6)
             ON CONFLICT(kind, binding) DO UPDATE SET token_hash = excluded.token_hash, user_id = excluded.user_id,
               payload = excluded.payload, expires_at_ms = excluded.expires_at_ms"
        )
        .bind(&hash)
        .bind(challenge_kind(pending))
        .bind(binding)
        .bind(pending.user_id)
        .bind(payload)
        .bind(pending.expires.as_millisecond()),
        execute
    )
    .context("save TOTP challenge")?;
    Ok(token)
}

fn challenge_kind(pending: &PendingTotp) -> &'static str {
    if pending.ldap_identity.is_some() {
        LDAP_TOTP_LOGIN_KIND
    } else {
        TOTP_LOGIN_KIND
    }
}

async fn consume_recovery_code(
    tx: &mut UploadTransaction,
    user_id: i64,
    code: &str,
) -> Result<bool> {
    // Hash the submitted recovery code verbatim before lookup.
    let used: Vec<i64> = storage_query!(
        tx,
        sqlx::query_scalar(
            "UPDATE totp_recovery_codes SET used_at = $1
             WHERE user_id = $2 AND code_hash = $3 AND used_at IS NULL RETURNING id"
        )
        .bind(crate::catalog::now())
        .bind(user_id)
        .bind(sha256_hex(code)),
        fetch_all
    )
    .context("consume TOTP recovery code")?;
    Ok(!used.is_empty())
}

pub(crate) fn sha256_hex(value: &str) -> String {
    hex::encode(Sha256::digest(value))
}

pub(crate) fn verify_code(secret: &str, code: &str, timestamp: i64) -> bool {
    let code = code.trim();
    if code.len() != 6 || !code.bytes().all(|byte| byte.is_ascii_digit()) {
        return false;
    }
    let encoded: Vec<u8> = secret
        .bytes()
        .filter(|byte| !matches!(byte, b' ' | b'\r' | b'\n'))
        .map(|byte| byte.to_ascii_uppercase())
        .collect();
    let Ok(key) = BASE32_NOPAD.decode(&encoded) else {
        return false;
    };
    if key.is_empty() {
        return false;
    }
    let Ok(mac) = Hmac::<Sha1>::new_from_slice(&key) else {
        return false;
    };
    let counter = (timestamp / 30) as u64;
    let expected = CtOutput::<Sha256>::new(Sha256::digest(code));
    let mut valid = false;
    for window in [counter.wrapping_sub(1), counter, counter.wrapping_add(1)] {
        let mut hmac = mac.clone();
        hmac.update(&window.to_be_bytes());
        let hash = hmac.finalize().into_bytes();
        let offset = usize::from(hash[hash.len() - 1] & 0x0f);
        let truncated = u32::from_be_bytes([
            hash[offset] & 0x7f,
            hash[offset + 1],
            hash[offset + 2],
            hash[offset + 3],
        ]);
        let current = format!("{:06}", truncated % 1_000_000);
        valid |= CtOutput::<Sha256>::new(Sha256::digest(current)) == expected;
    }
    valid
}
