mod credential;
mod legacy;

use std::time::Duration;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use forged_store::StoredPasskey;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use url::{Host, Url};
use webauthn_rs_core::{
    WebauthnCore,
    proto::{
        AttestationConveyancePreference, AuthenticationState, CreationChallengeResponse,
        CredentialID, ParsedAttestationData, PublicKeyCredential, RegisterPublicKeyCredential,
        RegistrationState, RequestChallengeResponse, UserVerificationPolicy,
    },
};

const TIMEOUT: Duration = Duration::from_secs(300);

pub(crate) struct Passkeys {
    core: WebauthnCore,
    origin: String,
    rp_id: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Registration {
    state: RegistrationState,
    challenge: String,
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Authentication {
    state: AuthenticationState,
    challenge: String,
}

pub(crate) struct RegisteredCredential {
    pub id: String,
    pub payload: String,
}

impl Passkeys {
    pub(crate) fn configure(public_url: &str) -> Option<Self> {
        let url = Url::parse(public_url.trim()).ok()?;
        let Host::Domain(rp_id) = url.host()? else {
            return None;
        };
        if (url.scheme() != "https" && !(url.scheme() == "http" && rp_id == "localhost"))
            || !url.username().is_empty()
            || url.password().is_some()
        {
            return None;
        }
        let rp_id = rp_id.to_owned();
        let origin = url.origin().ascii_serialization();
        let origin_url = Url::parse(&origin).ok()?;
        // Keep Go's opaque 32-byte account handles. The core builder
        // accepts arbitrary handles and the Forge origin is an exact match.
        let core = WebauthnCore::new_unsafe_experts_only(
            "Forge",
            &rp_id,
            vec![origin_url],
            TIMEOUT,
            Some(false),
            Some(false),
        );
        Some(Self {
            core,
            origin,
            rp_id,
        })
    }

    pub(crate) fn origin(&self) -> &str {
        &self.origin
    }
    pub(crate) fn rp_id(&self) -> &str {
        &self.rp_id
    }

    pub(crate) fn browser_digest(&self, csrf_cookie: &str) -> String {
        hex::encode(Sha256::digest(
            format!("{}\0{csrf_cookie}", self.origin).as_bytes(),
        ))
    }

    pub(crate) fn begin_registration(
        &self,
        handle: &str,
        username: &str,
        keys: &[StoredPasskey],
    ) -> Result<(CreationChallengeResponse, Registration)> {
        let handle = URL_SAFE_NO_PAD
            .decode(handle)
            .context("decode saved passkey user handle")?;
        ensure!(handle.len() == 32, "invalid passkey user handle");
        let exclusions = keys
            .iter()
            .filter(|key| key.rp_id == self.rp_id)
            .map(|key| {
                URL_SAFE_NO_PAD
                    .decode(&key.credential_id)
                    .map(CredentialID::from)
            })
            .collect::<Result<Vec<_>, _>>()
            .context("decode existing passkey IDs")?;
        let builder = self
            .core
            .new_challenge_register_builder(&handle, username, username)?
            .attestation(AttestationConveyancePreference::None)
            .user_verification_policy(UserVerificationPolicy::Required)
            .require_resident_key(true)
            .exclude_credentials(Some(exclusions))
            .credential_algorithms(legacy::ALGORITHMS.to_vec());
        let (options, state) = self.core.generate_challenge_register(builder)?;
        let challenge = URL_SAFE_NO_PAD.encode(options.public_key.challenge.as_slice());
        Ok((options, Registration { state, challenge }))
    }

    pub(crate) fn register(
        &self,
        state: &Registration,
        raw: &RegisterPublicKeyCredential,
    ) -> Result<RegisteredCredential> {
        legacy::check_client(
            raw.response.client_data_json.as_slice(),
            "webauthn.create",
            &self.origin,
            &state.challenge,
        )?;
        let parts = credential::RegistrationParts::parse(raw)?;
        let attestation_type = if parts.key().for_core().is_some() {
            let verified = self.core.register_credential(raw, &state.state, None)?;
            ensure!(
                verified.user_verified && verified.cred_id.as_slice() == raw.raw_id.as_slice(),
                "invalid registration identity"
            );
            match verified.attestation.data {
                ParsedAttestationData::Basic(_) => "basic_full",
                ParsedAttestationData::Self_ => "basic_surrogate",
                ParsedAttestationData::AttCa(_) => "attca",
                ParsedAttestationData::AnonCa(_) => "anonca",
                _ => "none",
            }
        } else {
            // The relying party requests no attestation, so browsers supply
            // an empty attestation statement for otherwise valid legacy keys.
            parts.verify_without_attestation()?;
            "none"
        };
        parts.go_credential(raw, &self.rp_id, attestation_type)
    }

    pub(crate) fn begin_authentication(
        &self,
    ) -> Result<(RequestChallengeResponse, Authentication)> {
        let builder = self
            .core
            .new_challenge_authenticate_builder(vec![], Some(UserVerificationPolicy::Required))?;
        let (options, state) = self.core.generate_challenge_authenticate(builder)?;
        let challenge = URL_SAFE_NO_PAD.encode(options.public_key.challenge.as_slice());
        Ok((options, Authentication { state, challenge }))
    }

    pub(crate) fn authenticate(
        &self,
        state: Authentication,
        raw: &PublicKeyCredential,
        stored: &StoredPasskey,
    ) -> Result<String> {
        ensure!(
            stored.rp_id == self.rp_id
                && stored.credential_id == URL_SAFE_NO_PAD.encode(raw.raw_id.as_slice())
                && raw.id == stored.credential_id
                && raw.type_ == "public-key",
            "invalid passkey identity"
        );
        legacy::check_client(
            raw.response.client_data_json.as_slice(),
            "webauthn.get",
            &self.origin,
            &state.challenge,
        )?;
        let mut credential = credential::GoCredential::decode(stored, raw)?;
        if let Some(key) = credential.core_credential() {
            let mut auth = state.state;
            auth.set_allowed_credentials(vec![key]);
            let result = self.core.authenticate_credential(raw, &auth)?;
            ensure!(result.user_verified(), "passkey requires user verification");
            credential.advance(
                result.counter(),
                result.backup_eligible(),
                result.backup_state(),
            )?;
        } else {
            let authenticator = legacy::verify_assertion(&self.rp_id, raw, credential.key())?;
            credential.advance(
                authenticator.counter,
                authenticator.backup_eligible(),
                authenticator.backup_state(),
            )?;
        }
        credential.encode()
    }
}
