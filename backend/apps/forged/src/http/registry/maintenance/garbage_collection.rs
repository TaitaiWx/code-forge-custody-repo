use std::{collections::HashSet, path::Path};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use chrono::{DateTime, Utc};
use forged_store::Store;
use tokio_util::sync::CancellationToken;

use super::{JobProgress, PAGE, running};
use crate::{
    http::registry::{
        blob,
        manifest::{Descriptor, Manifest},
    },
    object_storage::remove_local,
};

/// The caller holds the same exclusive volume lock used by Go. Package
/// writers cannot add references while the reachability scan and unlink run.
pub(super) async fn collect(
    store: &Store,
    root: &Path,
    before: DateTime<Utc>,
    stop: &CancellationToken,
    progress: &mut JobProgress,
) -> Result<()> {
    let mut after = String::new();
    let mut candidates = store.registry_gc_candidates(before, &after, PAGE).await?;
    if candidates.is_empty() {
        return Ok(());
    }
    let live = manifest_reachability(store, root, stop).await?;
    while !candidates.is_empty() {
        for digest in candidates {
            running(stop)?;
            progress.seen += 1;
            if !live.contains(&digest) && store.registry_blob_reclaimable(&digest, before).await? {
                let key = blob::key(&digest).context("invalid digest in registry metadata")?;
                remove_local(root, &key)
                    .await
                    .context("remove unreferenced registry blob")?;
                ensure!(
                    store.remove_registry_blob_record(&digest, before).await?,
                    "registry blob metadata changed during collection"
                );
                progress.acted += 1;
            }
            after = digest;
        }
        candidates = store.registry_gc_candidates(before, &after, PAGE).await?;
    }
    Ok(())
}

async fn manifest_reachability(
    store: &Store,
    root: &Path,
    stop: &CancellationToken,
) -> Result<HashSet<String>> {
    let mut after = 0;
    let mut live = HashSet::new();
    let mut visited = HashSet::new();
    // Include trashed package roots and old manifests with no reference index.
    loop {
        running(stop)?;
        let roots = store.registry_manifest_roots(after, PAGE).await?;
        if roots.is_empty() {
            break;
        }
        for row in roots {
            running(stop)?;
            after = row.id;
            if visited.contains(&row.digest) {
                continue;
            }
            let document = root_manifest(root, &row.digest, &row.metadata).await?;
            visited.insert(row.digest);
            traverse(root, document, stop, &mut live, &mut visited).await?;
        }
    }
    Ok(live)
}

async fn root_manifest(root: &Path, digest: &str, metadata: &str) -> Result<Manifest> {
    if !metadata.is_empty()
        && metadata.len() as u64 <= blob::MANIFEST_LIMIT
        && blob::matches_digest(digest, metadata.as_bytes())
    {
        return serde_json::from_str(metadata).with_context(|| format!("decode OCI root {digest}"));
    }
    let bytes = blob::manifest_on_volume(root, digest)
        .await
        .with_context(|| format!("read OCI root {digest}"))?
        .with_context(|| format!("OCI root {digest} has no verifiable copy"))?;
    serde_json::from_slice(&bytes).with_context(|| format!("decode OCI root {digest}"))
}

struct ChildManifest {
    descriptor: Descriptor,
    subject: bool,
}

async fn traverse(
    root: &Path,
    document: Manifest,
    stop: &CancellationToken,
    live: &mut HashSet<String>,
    visited: &mut HashSet<String>,
) -> Result<()> {
    let mut pending = Vec::new();
    record_manifest(document, live, &mut pending);
    while let Some(child) = pending.pop() {
        running(stop)?;
        let digest = &child.descriptor.digest;
        if digest.is_empty() {
            ensure!(
                child.subject || !child.descriptor.urls.is_empty(),
                "required OCI child digest is missing"
            );
            continue;
        }
        if visited.contains(digest) {
            continue;
        }
        if let Some(document) = child_manifest(root, &child).await? {
            visited.insert(child.descriptor.digest);
            record_manifest(document, live, &mut pending);
        }
    }
    Ok(())
}

fn record_manifest(
    document: Manifest,
    live: &mut HashSet<String>,
    pending: &mut Vec<ChildManifest>,
) {
    for descriptor in document
        .config
        .into_iter()
        .chain(document.layers)
        .chain(document.blobs)
    {
        if blob::sha256(&descriptor.digest).is_some() {
            live.insert(descriptor.digest);
        }
    }
    for layer in document.fs_layers {
        if blob::sha256(&layer.blob_sum).is_some() {
            live.insert(layer.blob_sum);
        }
    }
    for child in document
        .manifests
        .into_iter()
        .map(|descriptor| ChildManifest {
            descriptor,
            subject: false,
        })
        .chain(document.subject.map(|descriptor| ChildManifest {
            descriptor,
            subject: true,
        }))
    {
        if blob::sha256(&child.descriptor.digest).is_some() {
            live.insert(child.descriptor.digest.clone());
        }
        pending.push(child);
    }
}

async fn child_manifest(root: &Path, child: &ChildManifest) -> Result<Option<Manifest>> {
    let digest = &child.descriptor.digest;
    let optional = child.subject || !child.descriptor.urls.is_empty();
    let bytes = if blob::sha256(digest).is_some() {
        blob::manifest_on_volume(root, digest)
            .await
            .with_context(|| format!("read OCI child {digest}"))?
    } else {
        ensure!(optional, "invalid local OCI child digest");
        return Ok(None);
    };
    if let Some(bytes) = bytes {
        return serde_json::from_slice(&bytes)
            .with_context(|| format!("decode OCI child {digest}"))
            .map(Some);
    }
    if let Some(data) = &child.descriptor.data {
        let data = data.as_str().context("invalid embedded OCI manifest")?;
        ensure!(
            data.len() as u64 <= blob::MANIFEST_LIMIT.div_ceil(3) * 4,
            "embedded OCI manifest exceeds size limit"
        );
        let decoded = STANDARD
            .decode(data)
            .context("decode embedded OCI manifest")?;
        ensure!(
            decoded.len() as u64 <= blob::MANIFEST_LIMIT && blob::matches_digest(digest, &decoded),
            "embedded OCI manifest checksum mismatch"
        );
        return serde_json::from_slice(&decoded)
            .context("parse embedded OCI manifest")
            .map(Some);
    }
    ensure!(optional, "required OCI child manifest {digest} is missing");
    Ok(None)
}
