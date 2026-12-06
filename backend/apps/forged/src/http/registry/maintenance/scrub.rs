use std::path::Path;

use anyhow::{Context, Result, ensure};
use forged_store::{RegistryBlob, Store};
use sha2::{Digest, Sha256};
use tokio::io::AsyncReadExt;
use tokio_util::sync::CancellationToken;

use super::{JobProgress, PAGE, running};
use crate::{http::registry::blob, object_storage::open_local};

const BYTES_PER_PASS: u64 = 5 << 30;

pub(super) async fn check(
    store: &Store,
    root: &Path,
    stop: &CancellationToken,
    progress: &mut JobProgress,
) -> Result<()> {
    progress.position = store.registry_scrub_position().await?;
    let mut buffer = vec![0u8; 128 * 1024];
    loop {
        running(stop)?;
        let entries = store.registry_blob_page(&progress.position, PAGE).await?;
        if entries.is_empty() {
            progress.position.clear();
            return Ok(());
        }
        for entry in entries {
            running(stop)?;
            let next_size = u64::try_from(entry.size).unwrap_or(0);
            if progress.bytes != 0
                && (progress.bytes >= BYTES_PER_PASS || next_size > BYTES_PER_PASS - progress.bytes)
            {
                return Ok(());
            }
            progress.seen += 1;
            if let Err(error) = checksum(root, &entry, &mut buffer, &mut progress.bytes, stop).await
            {
                running(stop)?;
                progress.acted += 1;
                if blob::sha256(&entry.digest).is_some() {
                    eprintln!(
                        "registry checksum scrub {} requires attention: {error:#}",
                        entry.digest
                    );
                } else {
                    eprintln!("registry checksum scrub found invalid blob metadata: {error:#}");
                }
            }
            progress.position = entry.digest;
        }
    }
}

async fn checksum(
    root: &Path,
    blob: &RegistryBlob,
    buffer: &mut [u8],
    bytes: &mut u64,
    stop: &CancellationToken,
) -> Result<()> {
    let expected = blob::sha256(&blob.digest).context("invalid recorded registry digest")?;
    let key = blob::key(&blob.digest).context("invalid registry key")?;
    let (file, size) = open_local(root, &key)
        .await
        .context("open registry blob for checksum scrub")?
        .context("registry blob file is missing")?;
    ensure!(
        i64::try_from(size) == Ok(blob.size),
        "registry blob size does not match recorded size"
    );
    let mut hasher = Sha256::new();
    let mut reader = file.take(size);
    loop {
        running(stop)?;
        let read = reader
            .read(buffer)
            .await
            .context("read registry blob for checksum scrub")?;
        if read == 0 {
            break;
        }
        *bytes = bytes.saturating_add(read as u64);
        hasher.update(&buffer[..read]);
    }
    let final_size = reader
        .get_ref()
        .metadata()
        .await
        .context("recheck registry blob size")?
        .len();
    ensure!(
        reader.limit() == 0 && final_size == size && hex::encode(hasher.finalize()) == expected,
        "registry blob checksum mismatch"
    );
    Ok(())
}
