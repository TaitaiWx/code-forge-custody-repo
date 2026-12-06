use std::{
    fs::OpenOptions,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, anyhow, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use ring::aead::{AES_256_GCM, Aad, LessSafeKey, NONCE_LEN, Nonce, UnboundKey};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;

const TOKEN_MAX_BYTES: u64 = 4096;

pub async fn load_key(data_dir: &Path) -> Result<LessSafeKey> {
    let path = data_dir.join(".internal_token");
    tokio::task::spawn_blocking(move || read_key(path))
        .await
        .context("read CI encryption key")?
}

fn read_key(path: PathBuf) -> Result<LessSafeKey> {
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options
        .open(path)
        .context("open existing Forge CI key material")?;
    ensure!(file.metadata()?.is_file(), "invalid Forge CI key file");
    let mut data = Zeroizing::new(Vec::new());
    file.take(TOKEN_MAX_BYTES + 1).read_to_end(&mut data)?;
    ensure!(
        data.len() as u64 <= TOKEN_MAX_BYTES,
        "invalid Forge CI key size"
    );
    let token = std::str::from_utf8(&data)?.trim();
    ensure!(token.len() >= 32, "invalid Forge CI key material");
    let mut digest = Sha256::new();
    digest.update(b"forged-ci-secret-v1\0");
    digest.update(token.as_bytes());
    let key = Zeroizing::new(<[u8; 32]>::from(digest.finalize()));
    Ok(LessSafeKey::new(
        UnboundKey::new(&AES_256_GCM, key.as_slice())
            .map_err(|_| anyhow!("invalid CI encryption key"))?,
    ))
}

pub fn encrypt(key: &LessSafeKey, plaintext: &str) -> Result<String> {
    let mut nonce = [0; NONCE_LEN];
    getrandom::fill(&mut nonce).map_err(|error| anyhow!("generate CI secret nonce: {error}"))?;
    let mut ciphertext =
        Zeroizing::new(Vec::with_capacity(plaintext.len() + AES_256_GCM.tag_len()));
    ciphertext.extend_from_slice(plaintext.as_bytes());
    key.seal_in_place_append_tag(
        Nonce::assume_unique_for_key(nonce),
        Aad::empty(),
        &mut *ciphertext,
    )
    .map_err(|_| anyhow!("encrypt CI secret"))?;
    let mut envelope = Vec::with_capacity(nonce.len() + ciphertext.len());
    envelope.extend_from_slice(&nonce);
    envelope.extend_from_slice(&ciphertext);
    Ok(STANDARD.encode(envelope))
}

pub fn decrypt(key: &LessSafeKey, encoded: &str) -> Option<Zeroizing<String>> {
    let mut bytes = Zeroizing::new(STANDARD.decode(encoded).ok()?);
    if bytes.len() < NONCE_LEN + AES_256_GCM.tag_len() {
        return None;
    }
    let (nonce, ciphertext) = bytes.split_at_mut(NONCE_LEN);
    let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
    let plaintext = key.open_in_place(nonce, Aad::empty(), ciphertext).ok()?;
    Some(Zeroizing::new(
        String::from_utf8_lossy(plaintext).into_owned(),
    ))
}
