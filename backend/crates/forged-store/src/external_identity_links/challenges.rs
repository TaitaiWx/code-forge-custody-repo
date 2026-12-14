use anyhow::{Context, Result};
use jiff::{SignedDuration, Timestamp};
use serde::{Serialize, de::DeserializeOwned};

use crate::{
    Pool, SsoProviderVersion, Store,
    browser_totp::sha256_hex,
    lfs_write::{UploadTransaction, storage_query},
};

use super::{
    IdentityLinkApproval, IdentityLinkError, IdentityLinkRequest, mutation_browser,
    require_provider,
};

const REQUEST: &str = "identity-link-request-rust";
pub(super) const APPROVAL: &str = "identity-link-approval-rust";
const TTL: SignedDuration = SignedDuration::from_mins(5);

impl Store {
    pub async fn save_identity_link_request(
        &self,
        session: &str,
        token: &str,
        request: &IdentityLinkRequest,
        version: Option<&SsoProviderVersion>,
    ) -> Result<(), IdentityLinkError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin identity verification")?;
        require_provider(&mut tx, version).await?;
        let browser = mutation_browser(&mut tx, session, &request.proof).await?;
        save(
            &mut tx,
            REQUEST,
            browser.identity.id,
            session,
            token,
            request,
        )
        .await?;
        tx.commit().await.context("commit identity verification")?;
        Ok(())
    }

    pub async fn consume_identity_link_request(
        &self,
        user_id: i64,
        session: &str,
        token: &str,
    ) -> Result<IdentityLinkRequest, IdentityLinkError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("claim identity verification")?;
        let request: IdentityLinkRequest = read_request(&mut tx, user_id, session, token)
            .await?
            .ok_or(IdentityLinkError::NotFound)?;
        mutation_browser(&mut tx, session, &request.proof).await?;
        let request = consume(&mut tx, REQUEST, user_id, session, token)
            .await?
            .ok_or(IdentityLinkError::NotFound)?;
        tx.commit()
            .await
            .context("commit identity verification claim")?;
        Ok(request)
    }

    pub async fn save_identity_link_approval(
        &self,
        session: &str,
        token: &str,
        approval: &IdentityLinkApproval,
        version: Option<&SsoProviderVersion>,
    ) -> Result<(), IdentityLinkError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin identity approval")?;
        require_provider(&mut tx, version).await?;
        let browser = mutation_browser(&mut tx, session, &approval.proof).await?;
        save(
            &mut tx,
            APPROVAL,
            browser.identity.id,
            session,
            token,
            approval,
        )
        .await?;
        tx.commit().await.context("commit identity approval")?;
        Ok(())
    }

    pub async fn read_identity_link_approval(
        &self,
        user_id: i64,
        session: &str,
        token: &str,
    ) -> Result<IdentityLinkApproval, IdentityLinkError> {
        let token = sha256_hex(token);
        let binding = sha256_hex(session);
        let since = Timestamp::now().as_millisecond();
        let sql = "SELECT payload FROM auth_challenges WHERE kind = $1 AND token_hash = $2
            AND binding = $3 AND user_id = $4 AND expires_at_ms > $5";
        macro_rules! read {
            ($pool:ident) => {
                sqlx::query_scalar(sql)
                    .bind(APPROVAL)
                    .bind(&token)
                    .bind(&binding)
                    .bind(user_id)
                    .bind(since)
                    .fetch_optional($pool)
                    .await
            };
        }
        let payload: Option<String> = match &self.pool {
            Pool::Sqlite(pool) => read!(pool),
            Pool::Postgres(pool) => read!(pool),
        }
        .context("read identity approval")?;
        let payload = payload.ok_or(IdentityLinkError::NotFound)?;
        let approval = serde_json::from_str(&payload).context("decode identity approval")?;
        Ok(approval)
    }
}

async fn read_request(
    tx: &mut UploadTransaction,
    user_id: i64,
    session: &str,
    token: &str,
) -> Result<Option<IdentityLinkRequest>> {
    let sql = "SELECT payload FROM auth_challenges WHERE kind = $1 AND token_hash = $2
        AND binding = $3 AND user_id = $4 AND expires_at_ms > $5";
    let payload: Option<String> = storage_query!(
        tx,
        sqlx::query_scalar(sql)
            .bind(REQUEST)
            .bind(sha256_hex(token))
            .bind(sha256_hex(session))
            .bind(user_id)
            .bind(Timestamp::now().as_millisecond()),
        fetch_optional
    )
    .context("read pending identity verification")?;
    payload
        .map(|payload| serde_json::from_str(&payload))
        .transpose()
        .context("decode identity verification")
}

pub(super) async fn claim_approval(
    tx: &mut UploadTransaction,
    session: &str,
    token: &str,
    user_id: i64,
) -> Result<Option<IdentityLinkApproval>> {
    consume(tx, APPROVAL, user_id, session, token).await
}

async fn save<T: Serialize>(
    tx: &mut UploadTransaction,
    kind: &str,
    user_id: i64,
    session: &str,
    token: &str,
    payload: &T,
) -> Result<()> {
    save_for_binding(tx, kind, user_id, &sha256_hex(session), token, payload).await
}

pub(super) async fn save_for_binding<T: Serialize>(
    tx: &mut UploadTransaction,
    kind: &str,
    user_id: i64,
    binding: &str,
    token: &str,
    payload: &T,
) -> Result<()> {
    let payload = serde_json::to_string(payload).context("encode identity challenge")?;
    let expiry = (Timestamp::now() + TTL).as_millisecond();
    storage_query!(tx, sqlx::query("INSERT INTO auth_challenges (kind, token_hash, binding, user_id, payload, expires_at_ms)
        VALUES ($1, $2, $3, $4, $5, $6) ON CONFLICT (kind, binding) DO UPDATE SET
          token_hash = excluded.token_hash, user_id = excluded.user_id, payload = excluded.payload,
          expires_at_ms = excluded.expires_at_ms")
        .bind(kind).bind(sha256_hex(token)).bind(binding).bind(user_id).bind(payload).bind(expiry), execute)
        .context("save identity challenge")?;
    Ok(())
}

async fn consume<T: DeserializeOwned>(
    tx: &mut UploadTransaction,
    kind: &str,
    user_id: i64,
    session: &str,
    token: &str,
) -> Result<Option<T>> {
    let since = Timestamp::now().as_millisecond();
    let payload: Option<String> = storage_query!(tx, sqlx::query_scalar("DELETE FROM auth_challenges WHERE kind = $1
        AND token_hash = $2 AND binding = $3 AND user_id = $4 AND expires_at_ms > $5 RETURNING payload")
        .bind(kind).bind(sha256_hex(token)).bind(sha256_hex(session)).bind(user_id).bind(since), fetch_optional)
        .context("consume identity challenge")?;
    payload
        .map(|payload| serde_json::from_str(&payload))
        .transpose()
        .context("decode identity challenge")
}
