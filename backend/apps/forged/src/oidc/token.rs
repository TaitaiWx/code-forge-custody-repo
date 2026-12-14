use anyhow::{Context, Result, anyhow, ensure};
use aws_lc_rs::{rsa::PublicKeyComponents, signature};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use hmac::digest::CtOutput;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use super::IdentityClaims;

#[derive(Deserialize)]
pub(super) struct Keys {
    keys: Vec<Jwk>,
}

#[derive(Deserialize)]
struct Jwk {
    kty: String,
    kid: Option<String>,
    #[serde(rename = "use")]
    purpose: Option<String>,
    alg: Option<String>,
    key_ops: Option<Vec<String>>,
    n: Option<String>,
    e: Option<String>,
    crv: Option<String>,
    x: Option<String>,
    y: Option<String>,
}

#[derive(Deserialize)]
struct Header {
    alg: String,
    kid: Option<String>,
    crit: Option<Vec<String>>,
    b64: Option<bool>,
}

#[derive(Deserialize)]
struct Claims {
    iss: String,
    aud: Audience,
    azp: Option<String>,
    exp: f64,
    nbf: Option<f64>,
    iat: Option<f64>,
    nonce: String,
    #[serde(flatten)]
    identity: IdentityClaims,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Audience {
    One(String),
    Many(Vec<String>),
}

pub(super) fn verify(
    token: &str,
    keys: &Keys,
    issuer: &str,
    client_id: &str,
    nonce: &str,
) -> Result<IdentityClaims> {
    let (signed, signature) = token
        .rsplit_once('.')
        .context("invalid ID token encoding")?;
    let (header, payload) = signed
        .split_once('.')
        .context("invalid ID token encoding")?;
    let header: Header = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(header)?)?;
    ensure!(
        header.crit.is_none() && header.b64 != Some(false),
        "unsupported ID token header"
    );
    let algorithm =
        SigningAlgorithm::parse(&header.alg).context("unsupported ID token algorithm")?;
    let mut candidates = keys.keys.iter().filter(|key| {
        header
            .kid
            .as_ref()
            .is_none_or(|id| key.kid.as_ref() == Some(id))
            && key
                .purpose
                .as_deref()
                .is_none_or(|purpose| purpose == "sig")
            && key.alg.as_deref().is_none_or(|alg| alg == header.alg)
            && key
                .key_ops
                .as_ref()
                .is_none_or(|ops| ops.iter().any(|op| op == "verify"))
            && algorithm.matches_key(key)
    });
    let key = candidates.next().context("no ID token signing key")?;
    ensure!(
        candidates.next().is_none(),
        "ambiguous ID token signing key"
    );
    algorithm.verify(key, signed.as_bytes(), &URL_SAFE_NO_PAD.decode(signature)?)?;

    let claims: Claims = serde_json::from_slice(&URL_SAFE_NO_PAD.decode(payload)?)?;
    ensure!(
        claims.iss == issuer && claims.identity.valid_subject(),
        "invalid ID token identity"
    );
    let audience = match &claims.aud {
        Audience::One(value) => std::slice::from_ref(value),
        Audience::Many(values) => values.as_slice(),
    };
    ensure!(
        audience.iter().any(|value| value == client_id),
        "invalid ID token audience"
    );
    ensure!(
        (audience.len() == 1 && claims.azp.is_none()) || claims.azp.as_deref() == Some(client_id),
        "invalid ID token authorized party"
    );
    let now = jiff::Timestamp::now().as_second() as f64;
    const SKEW: f64 = 60.;
    ensure!(
        now <= claims.exp + SKEW
            && claims.nbf.is_none_or(|time| time <= now + SKEW)
            && claims.iat.is_none_or(|time| time <= now + SKEW),
        "invalid ID token validity window"
    );
    ensure!(
        !nonce.is_empty()
            && CtOutput::<Sha256>::new(Sha256::digest(nonce.as_bytes()))
                == CtOutput::<Sha256>::new(Sha256::digest(claims.nonce.as_bytes())),
        "invalid ID token nonce"
    );
    Ok(claims.identity)
}

enum SigningAlgorithm {
    Rsa(&'static signature::RsaParameters),
    Ec(
        &'static signature::EcdsaVerificationAlgorithm,
        &'static str,
        usize,
    ),
}

impl SigningAlgorithm {
    fn parse(value: &str) -> Option<Self> {
        use signature::*;
        Some(match value {
            "RS256" => Self::Rsa(&RSA_PKCS1_2048_8192_SHA256),
            "RS384" => Self::Rsa(&RSA_PKCS1_2048_8192_SHA384),
            "RS512" => Self::Rsa(&RSA_PKCS1_2048_8192_SHA512),
            "PS256" => Self::Rsa(&RSA_PSS_2048_8192_SHA256),
            "PS384" => Self::Rsa(&RSA_PSS_2048_8192_SHA384),
            "PS512" => Self::Rsa(&RSA_PSS_2048_8192_SHA512),
            "ES256" => Self::Ec(&ECDSA_P256_SHA256_FIXED, "P-256", 32),
            "ES384" => Self::Ec(&ECDSA_P384_SHA384_FIXED, "P-384", 48),
            "ES512" => Self::Ec(&ECDSA_P521_SHA512_FIXED, "P-521", 66),
            _ => return None,
        })
    }

    fn matches_key(&self, key: &Jwk) -> bool {
        match self {
            Self::Rsa(_) => key.kty == "RSA" && key.n.is_some() && key.e.is_some(),
            Self::Ec(_, curve, _) => {
                key.kty == "EC"
                    && key.crv.as_deref() == Some(*curve)
                    && key.x.is_some()
                    && key.y.is_some()
            }
        }
    }

    fn verify(&self, key: &Jwk, message: &[u8], signature: &[u8]) -> Result<()> {
        let component = |value: &Option<String>| -> Result<Vec<u8>> {
            Ok(URL_SAFE_NO_PAD
                .decode(value.as_deref().context("missing signing key parameter")?)?)
        };
        match self {
            Self::Rsa(algorithm) => {
                let n = component(&key.n)?;
                let e = component(&key.e)?;
                ensure!(
                    (256..=1024).contains(&n.len()) && (1..=8).contains(&e.len()),
                    "invalid RSA signing key size"
                );
                PublicKeyComponents { n, e }.verify(algorithm, message, signature)
            }
            Self::Ec(algorithm, _, size) => {
                let x = component(&key.x)?;
                let y = component(&key.y)?;
                ensure!(
                    x.len() == *size && y.len() == *size,
                    "invalid elliptic curve signing key size"
                );
                let mut point = Vec::with_capacity(1 + 2 * size);
                point.push(4);
                point.extend_from_slice(&x);
                point.extend_from_slice(&y);
                signature::UnparsedPublicKey::new(*algorithm, point).verify(message, signature)
            }
        }
        .map_err(|_| anyhow!("invalid ID token signature"))
    }
}
