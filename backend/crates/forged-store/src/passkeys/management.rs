use anyhow::{Context, Result, anyhow};
use data_encoding::BASE64URL_NOPAD;
use serde_json::json;

use crate::{
    AccountCredential, BrowserCredentialProof, LoginContext, Store,
    authentication::ACTIVE_USER,
    catalog::now,
    lfs_write::{UploadTransaction, storage_query},
    site_settings::lock_site_admin,
};

use super::{KEY_COLUMNS, PasskeyError, StoredPasskey, verified_browser};

pub struct PasskeyRegistration<'a> {
    pub rp_id: &'a str,
    pub name: &'a str,
    pub credential_id: &'a str,
    pub credential: &'a str,
}

impl Store {
    pub async fn prepare_passkey_registration(
        &self,
        session: &str,
        proof: &BrowserCredentialProof,
    ) -> Result<String, PasskeyError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin passkey registration")?;
        let browser = verified_browser(&mut tx, session, proof).await?;
        require_capacity(&mut tx, browser.identity.id).await?;
        let mut bytes = [0; 32];
        getrandom::fill(&mut bytes)
            .map_err(|error| anyhow!("generate passkey user handle: {error}"))?;
        let candidate = BASE64URL_NOPAD.encode(&bytes);
        storage_query!(
            &mut tx,
            sqlx::query(
                "INSERT INTO passkey_user_handles (user_id, handle) VALUES ($1, $2)
            ON CONFLICT (user_id) DO NOTHING"
            )
            .bind(browser.identity.id)
            .bind(candidate),
            execute
        )
        .context("set passkey user handle")?;
        let handle = storage_query!(
            &mut tx,
            sqlx::query_scalar("SELECT handle FROM passkey_user_handles WHERE user_id = $1")
                .bind(browser.identity.id),
            fetch_one
        )
        .context("read passkey user handle")?;
        tx.commit().await.context("commit passkey handle")?;
        Ok(handle)
    }

    pub async fn create_passkey(
        &self,
        session: &str,
        proof: &BrowserCredentialProof,
        new: PasskeyRegistration<'_>,
        info: LoginContext<'_>,
    ) -> Result<StoredPasskey, PasskeyError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin storing passkey")?;
        let browser = verified_browser(&mut tx, session, proof).await?;
        let user = browser.identity;
        require_capacity(&mut tx, user.id).await?;
        let sql = format!("INSERT INTO user_passkeys (user_id, rp_id, credential_id, name, credential, created_at)
            VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT(rp_id, credential_id) DO NOTHING RETURNING {KEY_COLUMNS}");
        let key: Option<StoredPasskey> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql))
                .bind(user.id)
                .bind(new.rp_id)
                .bind(new.credential_id)
                .bind(new.name)
                .bind(new.credential)
                .bind(now()),
            fetch_optional
        )
        .context("register passkey")?;
        let key = key.ok_or(PasskeyError::AlreadyRegistered)?;
        audit(
            &mut tx,
            (user.id, &user.username),
            (user.id, &user.username),
            "auth.passkey.register",
            json!({ "passkey_id": key.id }),
            info,
        )
        .await?;
        tx.commit().await.context("commit passkey registration")?;
        Ok(key)
    }

    pub async fn delete_passkey(
        &self,
        session: &str,
        proof: &BrowserCredentialProof,
        id: i64,
        info: LoginContext<'_>,
    ) -> Result<(), PasskeyError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin passkey removal")?;
        let user = verified_browser(&mut tx, session, proof).await?.identity;
        let deleted: Option<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar(
                "DELETE FROM user_passkeys
            WHERE id = $1 AND user_id = $2 RETURNING id"
            )
            .bind(id)
            .bind(user.id),
            fetch_optional
        )
        .context("delete passkey")?;
        if deleted.is_none() {
            return Err(PasskeyError::NotFound);
        }
        audit(
            &mut tx,
            (user.id, &user.username),
            (user.id, &user.username),
            "auth.passkey.revoke",
            json!({ "passkey_id": id }),
            info,
        )
        .await?;
        tx.commit().await.context("commit passkey removal")?;
        Ok(())
    }

    pub async fn admin_revoke_passkeys(
        &self,
        actor_id: i64,
        credential: AccountCredential<'_>,
        username: &str,
        info: LoginContext<'_>,
    ) -> Result<(), PasskeyError> {
        let mut tx = self.begin_site_write_transaction().await?;
        let admin = lock_site_admin(&mut tx, actor_id, credential)
            .await?
            .ok_or(PasskeyError::AdminRequired)?;
        let name = tx.locking_sql("$1", "CAST($1 AS citext)");
        let lock = tx.locking_sql("", " FOR NO KEY UPDATE OF u");
        let sql = format!(
            "SELECT u.id, CAST(u.username AS TEXT) FROM users u WHERE u.username = {name} AND {ACTIVE_USER}{lock}"
        );
        let target: Option<(i64, String)> = storage_query!(
            &mut tx,
            sqlx::query_as(sqlx::AssertSqlSafe(sql)).bind(username),
            fetch_optional
        )
        .context("lock passkey recovery account")?;
        let (id, username) = target.ok_or(PasskeyError::NotFound)?;
        let keys: Vec<i64> = storage_query!(
            &mut tx,
            sqlx::query_scalar("DELETE FROM user_passkeys WHERE user_id = $1 RETURNING id")
                .bind(id),
            fetch_all
        )
        .context("revoke account passkeys")?;
        for sql in [
            "DELETE FROM auth_challenges WHERE user_id = $1",
            "DELETE FROM sessions WHERE user_id = $1",
        ] {
            storage_query!(&mut tx, sqlx::query(sql).bind(id), execute)
                .context("revoke browser credentials after passkey recovery")?;
        }
        audit(
            &mut tx,
            (actor_id, &admin),
            (id, &username),
            "user.passkeys.revoke_all",
            json!({ "passkeys_revoked": keys.len() }),
            info,
        )
        .await?;
        tx.commit().await.context("commit passkey recovery")?;
        Ok(())
    }
}

async fn require_capacity(tx: &mut UploadTransaction, user_id: i64) -> Result<(), PasskeyError> {
    let count: i64 = storage_query!(
        tx,
        sqlx::query_scalar("SELECT COUNT(*) FROM user_passkeys WHERE user_id = $1").bind(user_id),
        fetch_one
    )
    .context("check account passkey limit")?;
    if count >= 10 {
        return Err(PasskeyError::Limit);
    }
    Ok(())
}

async fn audit(
    tx: &mut UploadTransaction,
    actor: (i64, &str),
    target: (i64, &str),
    action: &str,
    detail: serde_json::Value,
    info: LoginContext<'_>,
) -> Result<()> {
    storage_query!(tx, sqlx::query("INSERT INTO audit_events
        (ts, actor_id, actor_name, action, target_type, target_id, target_name, ip, user_agent, detail)
        VALUES ($1, $2, $3, $4, 'user', $5, $6, $7, $8, $9)")
        .bind(now()).bind(actor.0).bind(actor.1).bind(action).bind(target.0).bind(target.1)
        .bind(info.ip).bind(info.user_agent).bind(detail.to_string()), execute).context("audit passkey change")?;
    Ok(())
}
