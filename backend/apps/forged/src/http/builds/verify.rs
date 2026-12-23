use super::RepositoryState;
use anyhow::{Context, Result, ensure};
use forged_store::{BuildArtifact, MAX_RUNNER_ARTIFACT_BYTES};
use russh::keys::{PublicKey, ssh_key::SshSig};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    io::{self, Read},
    path::Path,
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;

static READS: Semaphore = Semaphore::const_new(2);

async fn object(
    state: &RepositoryState,
    id: i64,
    actor: i64,
    limit: u64,
) -> Result<forged_objectstore::OpenedObject> {
    let item = state
        .store
        .artifact_download(id, Some(actor))
        .await?
        .filter(|a| a.can_read)
        .context("artifact unavailable")?;
    let (local, shared) = item.keys().context("invalid artifact path")?;
    let input = crate::object_storage::open_recorded(
        state.s3.as_ref(),
        &item.location,
        &shared,
        &state.data_dir.join("artifacts"),
        &local,
    )
    .await?
    .context("missing artifact")?;
    ensure!(
        input.len <= limit && input.len == u64::try_from(item.size)?,
        "invalid artifact size"
    );
    Ok(input)
}

pub(super) async fn check(
    state: &RepositoryState,
    repo: i64,
    actor: i64,
    mut build: BuildArtifact,
) -> Result<BuildArtifact> {
    let permit = READS.acquire().await?;
    let proof = if let Some(sig) = build.signature_id {
        let key = tokio::fs::read_to_string(
            state
                .data_dir
                .join("artifact-signers")
                .join(format!("{repo}.pub")),
        )
        .await
        .context("missing repository signing key")?;
        let key = PublicKey::from_openssh(key.trim())?;
        let mut signature = Vec::new();
        let file = object(state, sig, actor, 8192).await?;
        file.reader.take(8193).read_to_end(&mut signature).await?;
        let signature = SshSig::from_pem(signature)?;
        let namespace = format!("forge-{}-{}-{}", build.name, build.job_id, build.commit_sha);
        Some((key, signature, namespace))
    } else {
        None
    };
    let input = object(state, build.id, actor, MAX_RUNNER_ARTIFACT_BYTES).await?;
    let mut reader = input.reader.take(input.len + 1);
    let mut destination = if proof.is_some() {
        Some(tokio::fs::File::from_std(tempfile::tempfile()?))
    } else {
        None
    };
    let mut digest = Sha256::new();
    let mut buffer = vec![0u8; 128 << 10];
    let mut received = 0;
    loop {
        let n = reader.read(&mut buffer).await?;
        if n == 0 {
            break;
        }
        received += n as u64;
        digest.update(&buffer[..n]);
        if let Some(file) = &mut destination {
            file.write_all(&buffer[..n]).await?;
        }
    }
    let hash = hex::encode(digest.finalize());
    ensure!(
        received == input.len && (build.sha256.is_empty() || build.sha256 == hash),
        "artifact SHA-256 mismatch"
    );
    if let (Some(mut file), Some((key, signature, namespace))) = (destination, proof) {
        use tokio::io::AsyncSeekExt;
        file.flush().await?;
        file.rewind().await?;
        let file = file.into_std().await;
        let revision = build.commit_sha.clone();
        tokio::task::spawn_blocking(move || {
            let _guard = permit;
            verify_archive(
                std::io::BufReader::new(file),
                &revision,
                &key,
                &namespace,
                &signature,
            )
        })
        .await??;
    }
    build.verified_at = state
        .store
        .record_artifact_check(build.id, &hash, build.signature_id)
        .await?;
    build.sha256 = hash;
    Ok(build)
}

fn verify_archive(
    file: impl io::BufRead,
    revision: &str,
    key: &PublicKey,
    namespace: &str,
    signature: &SshSig,
) -> Result<()> {
    let gzip = flate2::bufread::GzDecoder::new(file);
    let mut tar = tar::Archive::new(gzip.take(MAX_RUNNER_ARTIFACT_BYTES + (16 << 20)));
    let mut pending = HashMap::new();
    let mut manifest = Vec::new();
    let mut commit = false;
    let mut remaining = MAX_RUNNER_ARTIFACT_BYTES;
    for (i, item) in tar.entries()?.raw(true).enumerate() {
        ensure!(i < 10000, "too many files");
        let mut entry = item?;
        let raw = std::str::from_utf8(&entry.path_bytes())?.to_owned();
        let name = raw.strip_prefix("./").unwrap_or(&raw);
        let kind = entry.header().entry_type();
        if kind.is_dir() && matches!(name, "" | "." | "./") {
            continue;
        }
        ensure!(
            !name.contains(['\\', '\0', '\n', '\r'])
                && !Path::new(name).is_absolute()
                && name
                    .trim_end_matches('/')
                    .split('/')
                    .all(|c| !matches!(c, "" | "." | "..")),
            "unsafe archive path"
        );
        if kind.is_dir() {
            continue;
        }
        ensure!(
            kind.is_file() && !name.ends_with('/'),
            "unsupported archive entry"
        );
        let size = entry.size();
        remaining = remaining.checked_sub(size).context("oversized archive")?;
        if name == "SHA256SUMS" {
            ensure!(
                manifest.is_empty() && (1..=2 << 20).contains(&size),
                "invalid checksum manifest"
            );
            entry.read_to_end(&mut manifest)?;
            continue;
        }
        let mut hash = Sha256::new();
        if name == "COMMIT" {
            ensure!(size <= 1024, "invalid COMMIT");
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            ensure!(text.trim() == revision, "incorrect commit");
            commit = true;
            hash.update(text.as_bytes());
        } else {
            ensure!(
                io::copy(&mut entry, &mut hash)? == size,
                "truncated archive"
            );
        }
        ensure!(
            pending
                .insert(name.to_string(), hex::encode(hash.finalize()))
                .is_none(),
            "duplicate file"
        );
    }
    let mut tail = tar.into_inner();
    let mut padding = [0; 8192];
    loop {
        let size = tail.read(&mut padding)?;
        if size == 0 {
            break;
        }
        ensure!(
            padding[..size].iter().all(|b| *b == 0),
            "unexpected data after archive"
        );
    }
    ensure!(
        tail.limit() > 0 && tail.into_inner().into_inner().fill_buf()?.is_empty(),
        "trailing or oversized archive"
    );
    ensure!(commit && !manifest.is_empty(), "missing provenance");
    for line in std::str::from_utf8(&manifest)?.lines() {
        let (hash, name) = line.split_once("  ").context("invalid checksum line")?;
        ensure!(
            pending.remove(name).as_deref() == Some(hash),
            "invalid checksum"
        );
    }
    ensure!(pending.is_empty(), "incomplete manifest");
    key.verify(namespace, &manifest, signature)
        .context("untrusted signature")
}

#[cfg(test)]
mod tests {
    use super::*;
    use russh::keys::{
        HashAlg, PrivateKey,
        ssh_key::private::{Ed25519Keypair, KeypairData},
    };

    fn package(data: &[u8], manifest: &[u8]) -> Result<Vec<u8>> {
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::fast(),
        ));
        for (name, bytes) in [
            ("COMMIT", &b"abc123\n"[..]),
            ("site/index.html", data),
            ("SHA256SUMS", manifest),
        ] {
            let mut header = tar::Header::new_gnu();
            header.set_size(bytes.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, name, bytes)?;
        }
        Ok(tar.into_inner()?.finish()?)
    }

    #[test]
    fn signed_artifact_binds_content_commit_job_and_key() -> Result<()> {
        let mut seed = [0; 32];
        getrandom::fill(&mut seed).map_err(|e| anyhow::anyhow!("{e}"))?;
        let key = PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&seed)), "")?;
        let namespace = "forge-web-42-abc123";
        let manifest = format!(
            "{:x}  COMMIT\n{:x}  site/index.html\n",
            Sha256::digest(b"abc123\n"),
            Sha256::digest(b"site")
        );
        let signature = key.sign(namespace, HashAlg::Sha512, manifest.as_bytes())?;
        let mut archive = package(b"site", manifest.as_bytes())?;
        let verify = |bytes: &[u8], revision: &str, ns: &str| {
            verify_archive(bytes, revision, key.public_key(), ns, &signature)
        };
        verify(&archive, "abc123", namespace)?;
        assert!(verify(&archive, "def456", namespace).is_err());
        assert!(verify(&archive, "abc123", "forge-web-43-abc123").is_err());
        assert!(
            verify(
                &package(b"changed", manifest.as_bytes())?,
                "abc123",
                namespace
            )
            .is_err()
        );
        let different = manifest.replace(
            &format!("{:x}", Sha256::digest(b"site")),
            &format!("{:x}", Sha256::digest(b"changed")),
        );
        assert!(
            verify(
                &package(b"changed", different.as_bytes())?,
                "abc123",
                namespace
            )
            .is_err()
        );
        seed[0] ^= 1;
        let other = PrivateKey::new(KeypairData::Ed25519(Ed25519Keypair::from_seed(&seed)), "")?;
        assert!(
            verify_archive(
                &archive[..],
                "abc123",
                other.public_key(),
                namespace,
                &signature
            )
            .is_err()
        );
        archive.push(0);
        assert!(verify(&archive, "abc123", namespace).is_err());
        Ok(())
    }
}
