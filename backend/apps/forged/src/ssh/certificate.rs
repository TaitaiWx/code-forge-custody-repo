use std::net::IpAddr;

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD_NO_PAD};
use forged_git::SshCertificateValidity;
use ipnet::IpNet;
use russh::keys::{Algorithm, Certificate, HashAlg, PublicKey};
use sha2::{Digest, Sha256};

use super::command::GitCommand;

pub(crate) fn registered_fingerprint(open_ssh: &str) -> Result<String> {
    if let Ok(certificate) = Certificate::from_openssh(open_ssh) {
        CertificatePolicy::read(&certificate)?;
        return certificate_fingerprint(&certificate);
    }
    Ok(PublicKey::from_openssh(open_ssh)?
        .fingerprint(HashAlg::Sha256)
        .to_string())
}

pub(super) fn certificate_fingerprint(certificate: &Certificate) -> Result<String> {
    // Go fingerprints the entire SSH certificate, including its issuer signature.
    let digest = Sha256::digest(certificate.to_bytes()?);
    Ok(format!("SHA256:{}", STANDARD_NO_PAD.encode(digest)))
}

pub(super) struct CertificatePolicy {
    pub(super) validity: SshCertificateValidity,
    pub(super) forced_command: Option<GitCommand>,
    source_networks: Option<Vec<IpNet>>,
}

impl CertificatePolicy {
    pub(super) fn read(certificate: &Certificate) -> Result<Self> {
        let validity = SshCertificateValidity {
            valid_after: certificate.valid_after(),
            valid_before: certificate.valid_before(),
        };
        ensure!(
            certificate.cert_type().is_user(),
            "expected SSH user certificate"
        );
        ensure!(
            validity.valid_after < validity.valid_before,
            "invalid SSH certificate validity"
        );
        if matches!(
            certificate.algorithm(),
            Algorithm::SkEd25519 | Algorithm::SkEcdsaSha2NistP256
        ) {
            // The current Russh handler receives the certificate without the
            // signature's user presence flags.
            ensure!(
                certificate
                    .extensions()
                    .get("no-touch-required")
                    .is_some_and(String::is_empty),
                "SSH certificate requires hardware user presence verification"
            );
        }
        let mut source_networks = None;
        let mut forced_command = None;
        for (name, value) in certificate.critical_options().iter() {
            match name.as_str() {
                "source-address" => {
                    source_networks = Some(
                        value
                            .split(',')
                            .map(str::parse)
                            .collect::<Result<Vec<IpNet>, _>>()
                            .context("invalid SSH certificate source address")?,
                    );
                }
                "force-command" => {
                    forced_command = Some(
                        GitCommand::parse(value.as_bytes())
                            .context("the SSH certificate must force a supported Git command")?,
                    );
                }
                _ => anyhow::bail!("unsupported SSH certificate critical option"),
            }
        }
        Ok(Self {
            validity,
            forced_command,
            source_networks,
        })
    }

    pub(super) fn allows_peer(&self, peer: IpAddr) -> bool {
        self.validity.is_current()
            && self.source_networks.as_ref().is_none_or(|networks| {
                networks.iter().any(|network| {
                    network.contains(&peer.to_canonical()) || network.contains(&peer)
                })
            })
    }
}

pub(super) fn allows_principal(certificate: &Certificate, ssh_user: &str, account: &str) -> bool {
    (ssh_user == "git" || ssh_user == account)
        && (certificate.valid_principals().is_empty()
            || certificate
                .valid_principals()
                .iter()
                .any(|principal| principal == ssh_user || principal == account))
}
