use std::{
    fs::OpenOptions,
    io::{self, Read, Write},
    path::Path,
};

use anyhow::{Context, Result, anyhow, ensure};
use russh::keys::{
    HashAlg, PrivateKey, PublicKey, decode_secret_key,
    ssh_key::{
        LineEnding,
        private::{Ed25519Keypair, KeypairData},
    },
};
use tempfile::NamedTempFile;
use zeroize::Zeroizing;

const MAX_KEY_BYTES: u64 = 64 * 1024;

#[derive(Clone, Default, serde::Serialize)]
pub(crate) struct HostFingerprint {
    fingerprint: String,
    public_key: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    host: Option<String>,
}

impl HostFingerprint {
    pub(super) fn from_key(key: &PublicKey, host: String) -> Result<Self> {
        let mut public_key = key.clone();
        public_key.set_comment("");
        Ok(Self {
            fingerprint: public_key.fingerprint(HashAlg::Sha256).to_string(),
            public_key: public_key.to_openssh()?.trim().to_owned(),
            host: Some(host),
        })
    }
}

pub(super) fn load_or_create(path: &Path) -> Result<PrivateKey> {
    match read(path)? {
        Some(key) => Ok(key),
        None => {
            let dir = path
                .parent()
                .context("SSH host key requires a parent directory")?;
            let mut seed = Zeroizing::new([0; 32]);
            getrandom::fill(&mut *seed)
                .map_err(|error| anyhow!("generate SSH host key: {error}"))?;
            let key = PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&seed)), "")?;
            let encoded = key.to_openssh(LineEnding::LF)?;
            let mut file = NamedTempFile::new_in(dir).context("create temporary SSH host key")?;
            file.write_all(encoded.as_bytes())
                .context("write SSH host key")?;
            file.as_file().sync_all().context("sync SSH host key")?;
            match file.persist_noclobber(path) {
                Ok(_) => {
                    std::fs::File::open(dir)?
                        .sync_all()
                        .context("sync SSH host key directory")?;
                    Ok(key)
                }
                Err(error) if error.error.kind() == io::ErrorKind::AlreadyExists => {
                    read(path)?.context("SSH host key disappeared during initialization")
                }
                Err(error) => Err(error.error).context("publish SSH host key"),
            }
        }
    }
}

fn read(path: &Path) -> Result<Option<PrivateKey>> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = match options.open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("open SSH host key"),
    };
    let metadata = file.metadata()?;
    ensure!(metadata.is_file(), "SSH host key must be a regular file");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        ensure!(
            metadata.permissions().mode() & 0o077 == 0,
            "SSH host key must be owner-only"
        );
    }
    let mut bytes = Zeroizing::new(Vec::new());
    file.take(MAX_KEY_BYTES + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_KEY_BYTES,
        "SSH host key is too large"
    );
    let text = std::str::from_utf8(&bytes)
        .context("decode SSH host key text")?
        .trim();
    let key = if text.starts_with("-----BEGIN OPENSSH PRIVATE KEY-----") {
        PrivateKey::from_openssh(text).context("parse OpenSSH host key")?
    } else {
        decode_secret_key(text, None).context("parse PEM SSH host key")?
    };
    ensure!(!key.is_encrypted(), "SSH host key must be unencrypted");
    Ok(Some(key))
}
