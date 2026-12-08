use anyhow::{Context, Result, bail, ensure};
use base64::{
    Engine,
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
};
use forged_store::StoredPasskey;
use serde::Deserialize;
use serde_cbor_2::Value as Cbor;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use webauthn_rs_core::proto::{
    AttestationFormat, Credential, ParsedAttestation, PublicKeyCredential,
    RegisterPublicKeyCredential, RegisteredExtensions, UserVerificationPolicy,
};

use super::{
    RegisteredCredential,
    legacy::{Authenticator, CredentialKey},
};

#[derive(Deserialize)]
struct Attestation {
    fmt: String,
    #[serde(rename = "authData")]
    authenticator: Cbor,
    #[serde(rename = "attStmt")]
    statement: Cbor,
}

pub(super) struct RegistrationParts {
    auth_data: Vec<u8>,
    id: Vec<u8>,
    key: CredentialKey,
    extensions_at: usize,
    fmt: String,
    statement: Cbor,
}

impl RegistrationParts {
    pub(super) fn parse(raw: &RegisterPublicKeyCredential) -> Result<Self> {
        let attestation: Attestation =
            serde_cbor_2::from_slice(raw.response.attestation_object.as_slice())?;
        let Cbor::Bytes(auth_data) = attestation.authenticator else {
            bail!("invalid attested credential data");
        };
        let length = u16::from_be_bytes(
            auth_data
                .get(53..55)
                .context("missing passkey ID length")?
                .try_into()?,
        ) as usize;
        ensure!((1..=1023).contains(&length), "invalid passkey ID length");
        let start = 55 + length;
        let id = auth_data
            .get(55..start)
            .context("incomplete passkey ID")?
            .to_vec();
        ensure!(
            raw.raw_id.as_slice() == id
                && raw.id == URL_SAFE_NO_PAD.encode(&id)
                && raw.type_ == "public-key",
            "attestation does not match supplied credential ID"
        );
        let mut decoder = serde_cbor_2::Deserializer::from_slice(&auth_data[start..]);
        let key = CredentialKey::parse(Cbor::deserialize(&mut decoder)?)?;
        let extensions_at = start + decoder.byte_offset();
        Ok(Self {
            auth_data,
            id,
            key,
            extensions_at,
            fmt: attestation.fmt,
            statement: attestation.statement,
        })
    }

    pub(super) fn key(&self) -> &CredentialKey {
        &self.key
    }

    pub(super) fn authenticator(&self, rp_id: &str) -> Result<Authenticator> {
        let authenticator = Authenticator::read(&self.auth_data, rp_id, true)?;
        let extensions = self
            .auth_data
            .get(self.extensions_at..)
            .context("invalid passkey extension offset")?;
        authenticator.check_extensions(extensions)?;
        Ok(authenticator)
    }

    pub(super) fn verify_without_attestation(&self) -> Result<()> {
        ensure!(
            self.fmt == "none"
                && matches!(&self.statement, Cbor::Map(statement) if statement.is_empty()),
            "this credential requires the attestation library for registration"
        );
        Ok(())
    }

    pub(super) fn go_credential(
        &self,
        raw: &RegisterPublicKeyCredential,
        rp_id: &str,
        attestation_type: &str,
    ) -> Result<RegisteredCredential> {
        let authenticator = self.authenticator(rp_id)?;
        let client = raw.response.client_data_json.as_slice();
        let encoded = json!({
            "id": STANDARD.encode(&self.id),
            "publicKey": STANDARD.encode(self.key.encoded()?),
            "attestationType": attestation_type,
            "attestationFormat": self.fmt,
            "transport": raw.response.transports,
            "flags": {
                "userPresent": true, "userVerified": true,
                "backupEligible": authenticator.backup_eligible(), "backupState": authenticator.backup_state(),
            },
            "authenticator": { "AAGUID": STANDARD.encode(&self.auth_data[37..53]), "signCount": authenticator.counter },
            "attestation": {
                "clientDataJSON": STANDARD.encode(client),
                "clientDataHash": STANDARD.encode(Sha256::digest(client)),
                "authenticatorData": STANDARD.encode(&self.auth_data),
                "publicKeyAlgorithm": self.key.algorithm(),
                "object": STANDARD.encode(raw.response.attestation_object.as_slice()),
            },
        });
        Ok(RegisteredCredential {
            id: URL_SAFE_NO_PAD.encode(&self.id),
            payload: serde_json::to_string(&encoded)?,
        })
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredCredentialFields {
    id: String,
    public_key: String,
    flags: CredentialFlags,
    authenticator: StoredAuthenticator,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct CredentialFlags {
    #[serde(default)]
    user_verified: bool,
    #[serde(default)]
    backup_eligible: bool,
    #[serde(default)]
    backup_state: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredAuthenticator {
    #[serde(default)]
    sign_count: u32,
    #[serde(default)]
    clone_warning: bool,
}

pub(super) struct GoCredential {
    payload: Value,
    fields: StoredCredentialFields,
    key: CredentialKey,
    id: Vec<u8>,
}

impl GoCredential {
    pub(super) fn decode(stored: &StoredPasskey, assertion: &PublicKeyCredential) -> Result<Self> {
        let fields: StoredCredentialFields = serde_json::from_str(&stored.credential)?;
        let id = STANDARD.decode(&fields.id)?;
        ensure!(
            id == assertion.get_credential_id()
                && (!fields.authenticator.clone_warning || fields.flags.backup_eligible),
            "invalid stored credential identity or counter"
        );
        let key = CredentialKey::parse(serde_cbor_2::from_slice(
            &STANDARD.decode(&fields.public_key)?,
        )?)?;
        let payload = serde_json::from_str(&stored.credential)?;
        Ok(Self {
            payload,
            fields,
            key,
            id,
        })
    }

    pub(super) fn key(&self) -> &CredentialKey {
        &self.key
    }

    pub(super) fn core_credential(&self) -> Option<Credential> {
        Some(Credential {
            cred_id: self.id.clone().into(),
            cred: self.key.for_core()?,
            // Synced credentials can return a counter from another device.
            // Retain the maximum in advance() instead of rejecting that login.
            counter: if self.fields.flags.backup_eligible {
                0
            } else {
                self.fields.authenticator.sign_count
            },
            transports: None,
            user_verified: self.fields.flags.user_verified,
            backup_eligible: self.fields.flags.backup_eligible,
            backup_state: self.fields.flags.backup_state,
            registration_policy: UserVerificationPolicy::Required,
            extensions: RegisteredExtensions::none(),
            attestation: ParsedAttestation::default(),
            attestation_format: AttestationFormat::None,
        })
    }

    pub(super) fn advance(&mut self, counter: u32, eligible: bool, backed_up: bool) -> Result<()> {
        let previous = self.fields.authenticator.sign_count;
        ensure!(
            eligible == self.fields.flags.backup_eligible && (!backed_up || eligible),
            "passkey backup flags changed"
        );
        let regression = (counter != 0 || previous != 0) && counter <= previous;
        ensure!(
            !regression || eligible,
            "passkey counter may indicate a copied authenticator"
        );
        // Preserve stored attestation data and update authenticator sign count and flags.
        self.payload["authenticator"]["signCount"] = json!(counter.max(previous));
        self.payload["authenticator"]["cloneWarning"] =
            json!(self.fields.authenticator.clone_warning || regression);
        self.payload["flags"]["userPresent"] = json!(true);
        self.payload["flags"]["userVerified"] = json!(true);
        self.payload["flags"]["backupState"] = json!(backed_up);
        Ok(())
    }

    pub(super) fn encode(self) -> Result<String> {
        Ok(serde_json::to_string(&self.payload)?)
    }
}
