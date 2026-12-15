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
        AttestationConveyancePreference, AuthenticationState, COSEAlgorithm,
        CreationChallengeResponse, Credential, CredentialID, PublicKeyCredential,
        RegisterPublicKeyCredential, RegistrationState, RequestChallengeResponse,
        UserVerificationPolicy,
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
        // Use opaque 32-byte account handles; the core builder accepts
        // arbitrary handles and the Forge origin is an exact match.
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
            .credential_algorithms(COSEAlgorithm::secure_algs());
        let (options, state) = self.core.generate_challenge_register(builder)?;
        let challenge = URL_SAFE_NO_PAD.encode(options.public_key.challenge.as_slice());
        Ok((options, Registration { state, challenge }))
    }

    pub(crate) fn register(
        &self,
        state: &Registration,
        raw: &RegisterPublicKeyCredential,
    ) -> Result<RegisteredCredential> {
        check_client(
            raw.response.client_data_json.as_slice(),
            "webauthn.create",
            &self.origin,
            &state.challenge,
        )?;
        let verified = self.core.register_credential(raw, &state.state, None)?;
        let id = URL_SAFE_NO_PAD.encode(verified.cred_id.as_slice());
        ensure!(
            verified.user_verified
                && verified.cred_id.as_slice() == raw.raw_id.as_slice()
                && (1..=1023).contains(&raw.raw_id.as_slice().len())
                && raw.id == id
                && raw.type_ == "public-key",
            "invalid registration identity"
        );
        Ok(RegisteredCredential {
            id,
            payload: serde_json::to_string(&verified)?,
        })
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
        check_client(
            raw.response.client_data_json.as_slice(),
            "webauthn.get",
            &self.origin,
            &state.challenge,
        )?;
        let mut credential: Credential = serde_json::from_str(&stored.credential)?;
        ensure!(
            credential.cred_id.as_slice() == raw.raw_id.as_slice() && credential.user_verified,
            "invalid stored passkey"
        );
        let mut auth = state.state;
        let mut allowed = credential.clone();
        // Synced devices can have independent signature counters.
        if allowed.backup_eligible {
            allowed.counter = 0;
        }
        auth.set_allowed_credentials(vec![allowed]);
        let result = self.core.authenticate_credential(raw, &auth)?;
        ensure!(
            result.user_verified()
                && result.cred_id() == &credential.cred_id
                && result.backup_eligible() == credential.backup_eligible
                && (!result.backup_state() || result.backup_eligible()),
            "invalid passkey verification"
        );
        credential.counter = credential.counter.max(result.counter());
        credential.backup_state = result.backup_state();
        Ok(serde_json::to_string(&credential)?)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ClientData {
    #[serde(rename = "type")]
    kind: String,
    challenge: String,
    origin: String,
    #[serde(default)]
    cross_origin: bool,
    top_origin: Option<String>,
}

fn check_client(data: &[u8], kind: &str, origin: &str, challenge: &str) -> Result<()> {
    let data: ClientData = serde_json::from_slice(data)?;
    ensure!(
        data.kind == kind
            && data.challenge == challenge
            && data.origin == origin
            && !data.cross_origin
            && data.top_origin.as_deref().is_none_or(|top| top == origin),
        "invalid passkey client data"
    );
    Ok(())
}
