use std::{collections::BTreeSet, time::Duration};

use anyhow::{Result, ensure};
use sequoia_openpgp::{
    Cert, KeyHandle, Packet, PacketPile,
    cert::CertParser,
    parse::{
        Parse,
        stream::{DetachedVerifierBuilder, MessageLayer, MessageStructure, VerificationHelper},
    },
    policy::StandardPolicy,
    serialize::SerializeInto,
};
use tokio::time::timeout;

use crate::{CompareError, ReadRepository};

pub const MAX_GPG_KEY_BYTES: usize = 256 * 1024;
const MAX_GPG_SIGNATURE_BYTES: usize = 64 * 1024;
const MAX_GPG_HANDLES: usize = 64;

pub struct GpgPublicKey {
    pub key_id: String,
    pub fingerprint: String,
    pub emails: String,
    pub armored: String,
    pub handles: Vec<String>,
}

impl GpgPublicKey {
    pub fn parse(input: &str) -> Result<Self> {
        let input = input.trim();
        ensure!(
            input.len() <= MAX_GPG_KEY_BYTES
                && input.starts_with("-----BEGIN PGP PUBLIC KEY BLOCK-----"),
            "an armored OpenPGP public key is required"
        );
        let cert = Cert::from_bytes(input)?;
        ensure!(!cert.is_tsk(), "a public key is required");
        let handles: BTreeSet<_> = cert
            .keys()
            .flat_map(|key| [key.key().keyid().to_hex(), key.key().fingerprint().to_hex()])
            .collect();
        ensure!(handles.len() <= MAX_GPG_HANDLES, "too many OpenPGP subkeys");
        let emails = cert
            .with_policy(&StandardPolicy::new(), None)?
            .userids()
            .filter_map(|entry| entry.userid().email().ok().flatten())
            .filter(|email| !email.contains('\0'))
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect::<Vec<_>>()
            .join(",");
        // Serialize the parsed public certificate so adjacent armor and
        // material outside the selected certificate are never persisted.
        let armored = String::from_utf8(cert.armored().to_vec()?)?;
        ensure!(
            armored.len() <= MAX_GPG_KEY_BYTES,
            "OpenPGP key is too large"
        );
        Ok(Self {
            key_id: cert.keyid().to_hex(),
            fingerprint: cert.fingerprint().to_hex(),
            emails,
            armored,
            handles: handles.into_iter().collect(),
        })
    }
}

pub enum CommitSignature {
    Unsigned,
    Unsupported,
    Gpg {
        signature: Vec<u8>,
        payload: Vec<u8>,
    },
}

impl ReadRepository {
    pub async fn commit_signature(&self, oid: &str) -> Result<CommitSignature> {
        if !matches!(oid.len(), 40 | 64) || !oid.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(CompareError::RefNotFound.into());
        }
        timeout(Duration::from_secs(5), async {
            let hash = self.resolve_commit(oid).await?;
            if !hash.is_some_and(|hash| hash.eq_ignore_ascii_case(oid)) {
                return Err(CompareError::RefNotFound.into());
            }
            let bytes = self.read_commit_bytes(oid).await?;
            Ok(split_signature(&bytes, oid.len()))
        })
        .await
        .map_err(|_| CompareError::TimedOut)?
    }
}

fn split_signature(bytes: &[u8], oid_length: usize) -> CommitSignature {
    let chosen = if oid_length == 64 {
        b"gpgsig-sha256 ".as_slice()
    } else {
        b"gpgsig ".as_slice()
    };
    let mut signature = Vec::new();
    let mut payload = Vec::new();
    let mut header = true;
    let mut signed = false;
    let mut discard = false;
    let mut read_signature = false;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if !header {
            payload.extend_from_slice(line);
        } else if line == b"\n" {
            payload.extend_from_slice(line);
            header = false;
        } else if let Some(line) = line.strip_prefix(b" ") {
            if read_signature {
                signature.extend_from_slice(line);
            } else if !discard {
                payload.push(b' ');
                payload.extend_from_slice(line);
            }
        } else {
            discard = line.starts_with(b"gpgsig ") || line.starts_with(b"gpgsig-sha256 ");
            read_signature = line.starts_with(chosen);
            if let Some(part) = line.strip_prefix(chosen) {
                if signed {
                    return CommitSignature::Unsupported;
                }
                signed = true;
                signature.extend_from_slice(part);
            } else if !discard {
                payload.extend_from_slice(line);
            }
        }
    }
    if !signed {
        return CommitSignature::Unsigned;
    }
    if signature.len() > MAX_GPG_SIGNATURE_BYTES
        || !signature.starts_with(b"-----BEGIN PGP SIGNATURE-----")
    {
        return CommitSignature::Unsupported;
    }
    CommitSignature::Gpg { signature, payload }
}

impl CommitSignature {
    pub fn issuers(signature: &[u8]) -> Result<Vec<String>> {
        let packets = PacketPile::from_bytes(signature)?;
        let mut children = packets.children();
        let (Some(Packet::Signature(packet)), None) = (children.next(), children.next()) else {
            anyhow::bail!("expected one OpenPGP signature packet");
        };
        let handles: BTreeSet<_> = packet
            .get_issuers()
            .into_iter()
            .map(|handle| handle.to_hex())
            .collect();
        ensure!(
            !handles.is_empty() && handles.len() <= MAX_GPG_HANDLES,
            "invalid OpenPGP issuer hints"
        );
        Ok(handles.into_iter().collect())
    }

    pub fn verify_gpg(signature: &[u8], payload: &[u8], public_keys: &[String]) -> Option<String> {
        let certs: Vec<Cert> = public_keys
            .iter()
            // A single stored key row may contain a multi-certificate keyring.
            .filter_map(|key| CertParser::from_bytes(key).ok())
            .flat_map(|keyring| keyring.flatten())
            .filter(|cert| !cert.is_tsk())
            .collect();
        let policy = StandardPolicy::new();
        let helper = VerifyCommit {
            certs,
            signer: None,
        };
        let mut verifier = DetachedVerifierBuilder::from_bytes(signature)
            .ok()?
            .with_policy(&policy, None, helper)
            .ok()?;
        verifier.verify_bytes(payload).ok()?;
        verifier.into_helper().signer
    }
}

struct VerifyCommit {
    certs: Vec<Cert>,
    signer: Option<String>,
}

impl VerificationHelper for VerifyCommit {
    fn get_certs(&mut self, _ids: &[KeyHandle]) -> Result<Vec<Cert>> {
        Ok(std::mem::take(&mut self.certs))
    }

    fn check(&mut self, structure: MessageStructure) -> Result<()> {
        for layer in structure {
            if let MessageLayer::SignatureGroup { results } = layer {
                for signature in results.into_iter().flatten() {
                    self.signer = Some(signature.ka.cert().fingerprint().to_hex());
                }
            }
        }
        ensure!(self.signer.is_some(), "OpenPGP signature did not verify");
        Ok(())
    }
}
