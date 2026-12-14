use anyhow::Context;
use jiff::Timestamp;

use crate::{
    SamlRequestState, SsoKind, SsoProviderVersion, Store,
    browser_totp::sha256_hex,
    lfs_write::{UploadTransaction, storage_query},
    saml_state,
};

use super::{
    IdentityLinkApproval, IdentityLinkError, SamlIdentityLinkRequest,
    challenges::{APPROVAL, save_for_binding},
    mutation_browser, require_provider,
};

const PENDING: &str = "saml-link-request-rust";

pub struct SamlLinkClaim<'a> {
    pub name: &'a str,
    pub issuer: &'a str,
    pub provider_tag: &'a str,
    pub subject: String,
    pub email: String,
    pub version: Option<&'a SsoProviderVersion>,
}

impl Store {
    pub async fn save_saml_link_request(
        &self,
        session: &str,
        request_id: &str,
        token: &str,
        pending: &SamlIdentityLinkRequest,
        version: Option<&SsoProviderVersion>,
    ) -> Result<(), IdentityLinkError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin SAML identity link")?;
        require_provider(&mut tx, version).await?;
        let browser = mutation_browser(&mut tx, session, &pending.proof).await?;
        save_for_binding(
            &mut tx,
            PENDING,
            browser.identity.id,
            &sha256_hex(session),
            token,
            pending,
        )
        .await?;
        saml_state::save_request(
            &mut tx,
            &pending.name,
            request_id,
            &SamlRequestState {
                return_to: String::new(),
                link_token: token.to_owned(),
            },
        )
        .await?;
        tx.commit().await.context("commit SAML identity link")?;
        Ok(())
    }

    pub async fn approve_saml_identity_link(
        &self,
        link_token: &str,
        approval_token: &str,
        claim: SamlLinkClaim<'_>,
    ) -> Result<(), IdentityLinkError> {
        let mut tx = self
            .begin_storage_transaction()
            .await
            .context("begin SAML link approval")?;
        require_provider(&mut tx, claim.version).await?;
        let claimed: Option<(i64, String, String)> = storage_query!(
            &mut tx,
            sqlx::query_as(
                "DELETE FROM auth_challenges WHERE kind = $1 AND token_hash = $2 AND expires_at_ms > $3
                 AND user_id IS NOT NULL RETURNING user_id, binding, payload"
            )
            .bind(PENDING)
            .bind(sha256_hex(link_token))
            .bind(Timestamp::now().as_millisecond()),
            fetch_optional
        ).context("consume SAML link request")?;
        let (user, binding, payload) = claimed.ok_or(IdentityLinkError::NotFound)?;
        let pending: SamlIdentityLinkRequest =
            serde_json::from_str(&payload).context("decode SAML link request")?;
        if pending.name != claim.name
            || pending.issuer != claim.issuer
            || pending.provider_tag != claim.provider_tag
        {
            return Err(IdentityLinkError::ProviderChanged);
        }
        let approval = IdentityLinkApproval {
            proof: pending.proof,
            kind: SsoKind::Saml,
            name: pending.name,
            issuer: pending.issuer,
            provider_tag: pending.provider_tag,
            display_name: pending.display_name,
            email: claim.email,
            subject: claim.subject,
        };
        // The IdP posts cross-site without the Forge session cookie. The
        // approval can only be confirmed with its original session and proof.
        save_for_binding(&mut tx, APPROVAL, user, &binding, approval_token, &approval).await?;
        tx.commit().await.context("commit SAML link approval")?;
        Ok(())
    }
}
