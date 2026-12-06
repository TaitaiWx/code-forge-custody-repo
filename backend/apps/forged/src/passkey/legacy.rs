use std::collections::BTreeMap;

use anyhow::{Context, Result, bail, ensure};
use openssl::{
    bn::BigNum,
    ec::{EcGroup, EcKey},
    hash::MessageDigest,
    nid::Nid,
    pkey::{Id, PKey, Public},
    rsa::{Padding, Rsa},
    sign::{RsaPssSaltlen, Verifier},
};
use serde::Deserialize;
use serde_cbor_2::Value;
use sha2::{Digest, Sha256};
use webauthn_rs_core::proto::{COSEAlgorithm, COSEKey, PublicKeyCredential};

pub(super) const ALGORITHMS: [COSEAlgorithm; 10] = [
    COSEAlgorithm::ES256,
    COSEAlgorithm::ES384,
    COSEAlgorithm::ES512,
    COSEAlgorithm::RS256,
    COSEAlgorithm::RS384,
    COSEAlgorithm::RS512,
    COSEAlgorithm::PS256,
    COSEAlgorithm::PS384,
    COSEAlgorithm::PS512,
    COSEAlgorithm::EDDSA,
];

pub(super) struct CredentialKey {
    value: Value,
    algorithm: COSEAlgorithm,
    public: PKey<Public>,
}

impl CredentialKey {
    pub(super) fn parse(value: Value) -> Result<Self> {
        let Value::Map(params) = &value else {
            bail!("invalid COSE public key");
        };
        let algorithm = COSEAlgorithm::try_from(number(params, 3)?)
            .ok()
            .filter(|algorithm| ALGORITHMS.contains(algorithm))
            .context("unsupported passkey algorithm")?;
        let public = match (number(params, 1)?, algorithm) {
            (2, COSEAlgorithm::ES256) => ec_key(params, 1, Nid::X9_62_PRIME256V1, 32)?,
            (2, COSEAlgorithm::ES384) => ec_key(params, 2, Nid::SECP384R1, 48)?,
            (2, COSEAlgorithm::ES512) => ec_key(params, 3, Nid::SECP521R1, 66)?,
            (
                3,
                COSEAlgorithm::RS256
                | COSEAlgorithm::RS384
                | COSEAlgorithm::RS512
                | COSEAlgorithm::PS256
                | COSEAlgorithm::PS384
                | COSEAlgorithm::PS512,
            ) => {
                let modulus = BigNum::from_slice(bytes(params, -1)?)?;
                let exponent = bytes(params, -2)?;
                ensure!(
                    (2048..=8192).contains(&modulus.num_bits())
                        && modulus.is_odd()
                        && (1..=8).contains(&exponent.len()),
                    "invalid passkey RSA key size"
                );
                let exponent = BigNum::from_slice(exponent)?;
                ensure!(
                    exponent.num_bits() > 1 && exponent.is_odd(),
                    "invalid passkey RSA exponent"
                );
                PKey::from_rsa(Rsa::from_public_components(modulus, exponent)?)?
            }
            (1, COSEAlgorithm::EDDSA) => {
                let id = match number(params, -1)? {
                    6 => Id::ED25519,
                    7 => Id::ED448,
                    _ => bail!("invalid passkey EdDSA curve"),
                };
                PKey::public_key_from_raw_bytes(bytes(params, -2)?, id)?
            }
            _ => bail!("passkey algorithm does not match its public key"),
        };
        Ok(Self {
            value,
            algorithm,
            public,
        })
    }

    pub(super) fn encoded(&self) -> Result<Vec<u8>> {
        Ok(serde_cbor_2::to_vec(&self.value)?)
    }

    pub(super) fn algorithm(&self) -> i64 {
        self.algorithm as i64
    }

    pub(super) fn for_core(&self) -> Option<COSEKey> {
        match self.algorithm {
            COSEAlgorithm::ES256 | COSEAlgorithm::RS256 | COSEAlgorithm::EDDSA => {
                COSEKey::try_from(&self.value).ok()
            }
            _ => None,
        }
    }

    fn verify(&self, signature: &[u8], message: &[u8]) -> Result<()> {
        use COSEAlgorithm::*;
        let mut verifier = match self.algorithm {
            EDDSA => Verifier::new_without_digest(&self.public)?,
            ES256 | RS256 | PS256 => Verifier::new(MessageDigest::sha256(), &self.public)?,
            ES384 | RS384 | PS384 => Verifier::new(MessageDigest::sha384(), &self.public)?,
            ES512 | RS512 | PS512 => Verifier::new(MessageDigest::sha512(), &self.public)?,
            _ => bail!("unsupported passkey algorithm"),
        };
        match self.algorithm {
            RS256 | RS384 | RS512 => verifier.set_rsa_padding(Padding::PKCS1)?,
            PS256 | PS384 | PS512 => {
                verifier.set_rsa_padding(Padding::PKCS1_PSS)?;
                verifier.set_rsa_pss_saltlen(RsaPssSaltlen::DIGEST_LENGTH)?;
                let digest = match self.algorithm {
                    PS256 => MessageDigest::sha256(),
                    PS384 => MessageDigest::sha384(),
                    _ => MessageDigest::sha512(),
                };
                verifier.set_rsa_mgf1_md(digest)?;
            }
            _ => {}
        }
        ensure!(
            verifier.verify_oneshot(signature, message)?,
            "invalid passkey signature"
        );
        Ok(())
    }
}

fn ec_key(
    params: &BTreeMap<Value, Value>,
    curve: i128,
    nid: Nid,
    size: usize,
) -> Result<PKey<Public>> {
    let x = bytes(params, -2)?;
    let y = bytes(params, -3)?;
    ensure!(
        number(params, -1)? == curve && x.len() == size && y.len() == size,
        "invalid passkey EC key"
    );
    let group = EcGroup::from_curve_name(nid)?;
    let x = BigNum::from_slice(x)?;
    let y = BigNum::from_slice(y)?;
    let key = EcKey::from_public_key_affine_coordinates(&group, &x, &y)?;
    key.check_key()?;
    Ok(PKey::from_ec_key(key)?)
}

fn bytes(params: &BTreeMap<Value, Value>, field: i128) -> Result<&[u8]> {
    match params.get(&Value::Integer(field)) {
        Some(Value::Bytes(bytes)) => Ok(bytes),
        _ => bail!("invalid COSE key parameter"),
    }
}

fn number(params: &BTreeMap<Value, Value>, field: i128) -> Result<i128> {
    match params.get(&Value::Integer(field)) {
        Some(Value::Integer(value)) => Ok(*value),
        _ => bail!("invalid COSE key parameter"),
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

pub(super) fn check_client(data: &[u8], kind: &str, origin: &str, challenge: &str) -> Result<()> {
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

pub(super) struct Authenticator {
    pub flags: u8,
    pub counter: u32,
}

impl Authenticator {
    pub(super) fn backup_eligible(&self) -> bool {
        self.flags & 0x08 != 0
    }
    pub(super) fn backup_state(&self) -> bool {
        self.flags & 0x10 != 0
    }

    pub(super) fn read(data: &[u8], rp_id: &str, attested: bool) -> Result<Self> {
        let head = data.get(..37).context("missing authenticator data")?;
        let hash = Sha256::digest(rp_id.as_bytes());
        let flags = head[32];
        let counter = u32::from_be_bytes(head[33..37].try_into()?);
        let result = Self { flags, counter };
        ensure!(
            &head[..32] == hash.as_slice()
                && flags & 0x05 == 0x05
                && (flags & 0x40 != 0) == attested
                && (!result.backup_state() || result.backup_eligible()),
            "invalid authenticator data for Forge"
        );
        Ok(result)
    }

    pub(super) fn check_extensions(&self, suffix: &[u8]) -> Result<()> {
        if self.flags & 0x80 != 0 {
            ensure!(
                matches!(serde_cbor_2::from_slice::<Value>(suffix)?, Value::Map(_)),
                "invalid authenticator extensions"
            );
        } else {
            ensure!(suffix.is_empty(), "unexpected authenticator data");
        }
        Ok(())
    }
}

pub(super) fn verify_assertion(
    rp_id: &str,
    raw: &PublicKeyCredential,
    key: &CredentialKey,
) -> Result<Authenticator> {
    let data = raw.response.authenticator_data.as_slice();
    let client = raw.response.client_data_json.as_slice();
    let authenticator = Authenticator::read(data, rp_id, false)?;
    authenticator.check_extensions(&data[37..])?;
    let mut signed = Vec::with_capacity(data.len() + 32);
    signed.extend_from_slice(data);
    signed.extend_from_slice(&Sha256::digest(client));
    key.verify(raw.response.signature.as_slice(), &signed)?;
    Ok(authenticator)
}
