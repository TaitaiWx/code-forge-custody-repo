use anyhow::{Context, Result, ensure};
use jiff::{SignedDuration, Timestamp};

use crate::{
    SsoProviderVersion, Store,
    browser_totp::sha256_hex,
    lfs_write::{UploadTransaction, storage_query},
    sso_providers::lock_sso_provider_version,
};

const REQUEST_TTL: SignedDuration = SignedDuration::from_mins(10);

#[derive(Default, sqlx::FromRow)]
pub struct SamlRequestState {
    pub return_to: String,
    pub link_token: String,
}

pub struct SamlAssertionClaim {
    pub id: String,
    pub expires: Timestamp,
}

impl Store {
    pub async fn save_saml_request(
        &self,
        provider: &str,
        request: &str,
        state: &SamlRequestState,
        version: Option<&SsoProviderVersion>,
    ) -> Result<bool> {
        let mut tx = self.begin_storage_transaction().await?;
        if !current_provider(&mut tx, version).await? {
            return Ok(false);
        }
        save_request(&mut tx, provider, request, state).await?;
        tx.commit().await.context("commit SAML request")?;
        Ok(true)
    }

    pub async fn claim_saml_assertions(
        &self,
        provider: &str,
        request: Option<&str>,
        assertions: &[SamlAssertionClaim],
        version: Option<&SsoProviderVersion>,
    ) -> Result<Option<SamlRequestState>> {
        ensure!(
            !assertions.is_empty(),
            "SAML response must identify an assertion"
        );
        let mut tx = self.begin_storage_transaction().await?;
        if !current_provider(&mut tx, version).await? {
            return Ok(None);
        }
        let now = Timestamp::now();
        let state = if let Some(request) = request {
            let pending = storage_query!(
                &mut tx,
                sqlx::query_as(
                    "DELETE FROM saml_login_state WHERE provider = $1 AND kind = 'request'
                    AND state_id = $2 AND expires_at > $3 RETURNING return_to, link_token"
                )
                .bind(provider)
                .bind(sha256_hex(request))
                .bind(now.as_millisecond()),
                fetch_optional
            )
            .context("consume matching SAML authentication request")?;
            let Some(state) = pending else {
                return Ok(None);
            };
            state
        } else {
            SamlRequestState::default()
        };

        for assertion in assertions {
            let expiry = assertion.expires.max(now + REQUEST_TTL).as_millisecond();
            let claim: Option<String> = storage_query!(
                &mut tx,
                sqlx::query_scalar(
                    "INSERT INTO saml_login_state (provider, kind, state_id, expires_at)
                    VALUES ($1, 'assertion', $2, $3) ON CONFLICT DO NOTHING RETURNING state_id"
                )
                .bind(provider)
                .bind(sha256_hex(&assertion.id))
                .bind(expiry),
                fetch_optional
            )
            .context("claim SAML assertion")?;
            if claim.is_none() {
                // Rolling back preserves the request for an unused response.
                return Ok(None);
            }
        }
        tx.commit().await.context("commit SAML assertion claims")?;
        Ok(Some(state))
    }
}

pub(crate) async fn save_request(
    tx: &mut UploadTransaction,
    provider: &str,
    request: &str,
    state: &SamlRequestState,
) -> Result<()> {
    storage_query!(
        tx,
        sqlx::query(
            "INSERT INTO saml_login_state
            (provider, kind, state_id, expires_at, return_to, link_token)
            VALUES ($1, 'request', $2, $3, $4, $5)"
        )
        .bind(provider)
        .bind(sha256_hex(request))
        .bind((Timestamp::now() + REQUEST_TTL).as_millisecond())
        .bind(&state.return_to)
        .bind(&state.link_token),
        execute
    )
    .context("save SAML authentication request")
}

async fn current_provider(
    tx: &mut UploadTransaction,
    version: Option<&SsoProviderVersion>,
) -> Result<bool> {
    match version {
        Some(version) => lock_sso_provider_version(tx, version).await,
        None => Ok(true),
    }
}
